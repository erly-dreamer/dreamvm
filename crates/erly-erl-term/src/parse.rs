//! Recursive-descent parser: `Vec<Token>` -> `Vec<Term>`.
//!
//! Entry points:
//! - [`parse_terms`]: zero or more period-terminated terms.
//! - [`parse_term`]: exactly one period-terminated term.
//!
//! Each top-level term is terminated by `.` (period). Whitespace between
//! consecutive terms is allowed but not required. The parser rejects
//! trailing content for `parse_term`.
//!
//! Reference grammar: `lib/stdlib/src/erl_parse.yrl` term/atomic productions.

use std::collections::HashSet;

use erly_etf::{BigInt, EtfFloat, Sign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::{ParseError, ParseErrorKind};
use crate::tokenize::{Token, TokenKind, tokenize};

/// Parse zero or more period-terminated Erlang terms from `bytes`.
///
/// Returns a `Vec<Term>` in source order, or a typed `ParseError` on the
/// first failure.
pub fn parse_terms(bytes: &[u8]) -> Result<Vec<Term>, ParseError> {
    let tokens = tokenize(bytes)?;
    let mut parser = Parser::new(&tokens);
    parser.parse_terms()
}

/// Parse exactly one period-terminated Erlang term from `bytes`.
///
/// Returns `ParseError` for empty input or trailing content after the period.
pub fn parse_term(bytes: &[u8]) -> Result<Term, ParseError> {
    let tokens = tokenize(bytes)?;
    let mut parser = Parser::new(&tokens);
    let terms = parser.parse_terms()?;
    match terms.len() {
        0 => Err(ParseError {
            line: 1,
            col: 1,
            kind: ParseErrorKind::EmptyInput,
        }),
        1 => {
            // There must be no remaining tokens after the single term.
            if parser.pos < parser.tokens.len() {
                let t = &parser.tokens[parser.pos];
                Err(ParseError {
                    line: t.line,
                    col: t.col,
                    kind: ParseErrorKind::TrailingContent,
                })
            } else {
                Ok(terms.into_iter().next().unwrap())
            }
        }
        // More than one term means trailing content for `parse_term`.
        _ => Err(ParseError {
            line: 1,
            col: 1,
            kind: ParseErrorKind::TrailingContent,
        }),
    }
}

// ---------------------------------------------------------------------------
// Parser internals
// ---------------------------------------------------------------------------

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Parser { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<&'a Token> {
        let t = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn expect(&mut self, expected: &'static str) -> Result<&'a Token, ParseError> {
        match self.advance() {
            Some(t) => Ok(t),
            None => Err(ParseError {
                line: self.last_line(),
                col: self.last_col(),
                kind: ParseErrorKind::UnexpectedEndOfInput { expected },
            }),
        }
    }

    fn expect_kind(
        &mut self,
        expected: &'static str,
        predicate: impl Fn(&TokenKind) -> bool,
    ) -> Result<&'a Token, ParseError> {
        match self.peek() {
            Some(t) if predicate(&t.kind) => {
                self.pos += 1;
                Ok(&self.tokens[self.pos - 1])
            }
            Some(t) => {
                let (line, col) = (t.line, t.col);
                let found = format!("{:?}", t.kind);
                Err(ParseError {
                    line,
                    col,
                    kind: ParseErrorKind::UnexpectedToken { expected, found },
                })
            }
            None => Err(ParseError {
                line: self.last_line(),
                col: self.last_col(),
                kind: ParseErrorKind::UnexpectedEndOfInput { expected },
            }),
        }
    }

    fn last_line(&self) -> u32 {
        self.tokens.last().map(|t| t.line).unwrap_or(1)
    }

    fn last_col(&self) -> u32 {
        self.tokens.last().map(|t| t.col).unwrap_or(1)
    }

    // -----------------------------------------------------------------------
    // Top level
    // -----------------------------------------------------------------------

    fn parse_terms(&mut self) -> Result<Vec<Term>, ParseError> {
        let mut terms = Vec::new();
        while self.peek().is_some() {
            let term = self.parse_term_expr()?;
            // Expect a period to terminate this term.
            self.expect_kind("'.'", |k| matches!(k, TokenKind::Dot))?;
            terms.push(term);
        }
        Ok(terms)
    }

    fn parse_term_expr(&mut self) -> Result<Term, ParseError> {
        let t = match self.peek() {
            Some(t) => t,
            None => {
                return Err(ParseError {
                    line: 1,
                    col: 1,
                    kind: ParseErrorKind::UnexpectedEndOfInput { expected: "term" },
                });
            }
        };

        match &t.kind {
            TokenKind::LBrace => self.parse_tuple(),
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LtLt => self.parse_binary(),
            TokenKind::Hash => self.parse_map(),
            TokenKind::Fun => {
                let (line, col) = (t.line, t.col);
                Err(ParseError {
                    line,
                    col,
                    kind: ParseErrorKind::UnsupportedSyntax {
                        shape: "fun M:F/A export expression",
                    },
                })
            }
            TokenKind::Atom(_) | TokenKind::QuotedAtom(_) => self.parse_atom_term(),
            TokenKind::Integer(_) => self.parse_integer_token(),
            TokenKind::NegativeInteger(_) => self.parse_negative_integer_token(),
            TokenKind::Float(_) => self.parse_float_token(),
            TokenKind::NegativeFloat(_) => self.parse_negative_float_token(),
            TokenKind::StringLit(_) => self.parse_string_token(),
            TokenKind::CharLit(_) => self.parse_char_token(),
            // Unary `+`: OTP erl_parse.yrl:1974-1976 -- `+Expr` normalises to
            // the value itself for integer/float/char operands.
            TokenKind::Plus => self.parse_prefix_plus(),
            // Unary `-` with whitespace before operand (`- 42`, `-$a`).
            // OTP erl_parse.yrl:1977-1979 -- `-Expr` negates integer/float/char.
            TokenKind::Minus => self.parse_prefix_minus(),
            other => {
                let (line, col) = (t.line, t.col);
                let found = format!("{other:?}");
                Err(ParseError {
                    line,
                    col,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "term",
                        found,
                    },
                })
            }
        }
    }

    // -----------------------------------------------------------------------
    // Atoms
    // -----------------------------------------------------------------------

    fn parse_atom_term(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let name = match &t.kind {
            TokenKind::Atom(s) => s.clone(),
            TokenKind::QuotedAtom(s) => s.clone(),
            _ => unreachable!(),
        };
        let atom = Atom::from_utf8(name.as_bytes()).map_err(|_| ParseError {
            line: t.line,
            col: t.col,
            kind: ParseErrorKind::AtomTooLong {
                detail: format!("atom '{name}' exceeds 255 bytes"),
            },
        })?;
        Ok(Term::Atom(atom))
    }

    // -----------------------------------------------------------------------
    // Integers
    // -----------------------------------------------------------------------

    fn parse_integer_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::Integer(s) => s.clone(),
            _ => unreachable!(),
        };
        parse_integer_str(&raw, t.line, t.col)
    }

    fn parse_negative_integer_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeInteger(s) => s.clone(),
            _ => unreachable!(),
        };
        parse_integer_str(&raw, t.line, t.col)
    }

    fn parse_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::Float(s) => s.clone(),
            _ => unreachable!(),
        };
        parse_float_str(&raw, t.line, t.col)
    }

    fn parse_negative_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeFloat(s) => s.clone(),
            _ => unreachable!(),
        };
        parse_float_str(&raw, t.line, t.col)
    }

    // -----------------------------------------------------------------------
    // Strings
    // -----------------------------------------------------------------------

    fn parse_string_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let mut codepoints = match t.kind.clone() {
            TokenKind::StringLit(cps) => cps,
            _ => unreachable!(),
        };
        // OTP erl_parse.yrl:619-621: adjacent whitespace-separated string
        // literals concatenate into one (`"abc" "def"` -> `"abcdef"`).
        // Whitespace-less adjacency (`"abc""def"`) is rejected by the
        // tokenizer (erl_scan.erl:1502-1505, scan_string_concat/6), so any
        // StringLit token reached here is guaranteed to be
        // whitespace-separated from its predecessor.
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::StringLit(_))) {
            let next = self.advance().unwrap();
            if let TokenKind::StringLit(cps) = next.kind.clone() {
                codepoints.extend(cps);
            }
        }
        Ok(codepoints_to_term(codepoints))
    }

    // -----------------------------------------------------------------------
    // Char literals
    // -----------------------------------------------------------------------

    fn parse_char_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let cp = match t.kind {
            TokenKind::CharLit(cp) => cp,
            _ => unreachable!(),
        };
        Ok(integer_from_u32(cp))
    }

    // -----------------------------------------------------------------------
    // Prefix operators: +term and -term
    //
    // OTP erl_parse.yrl:1974-1979:
    //   prefix_op '+' integer  -> integer
    //   prefix_op '+' float    -> float
    //   prefix_op '+' char     -> char value
    //   prefix_op '-' integer  -> negated integer
    //   prefix_op '-' float    -> negated float
    //   prefix_op '-' char     -> negated char value
    // -----------------------------------------------------------------------

    /// Parse `+ <operand>` where `+` has already been peeked.
    fn parse_prefix_plus(&mut self) -> Result<Term, ParseError> {
        let op_tok = self.advance().unwrap(); // consume '+'
        let (op_line, op_col) = (op_tok.line, op_tok.col);
        // After a `+` there may be whitespace (already skipped by the
        // tokenizer between tokens); peek the next token.
        match self.peek().map(|t| &t.kind) {
            Some(
                TokenKind::Integer(_)
                | TokenKind::NegativeInteger(_)
                | TokenKind::Float(_)
                | TokenKind::NegativeFloat(_)
                | TokenKind::CharLit(_),
            ) => {
                // `+x == x` for numeric operands.
                self.parse_term_expr()
            }
            Some(other) => {
                let found = format!("{other:?}");
                Err(ParseError {
                    line: op_line,
                    col: op_col,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "integer, float, or char after '+'",
                        found,
                    },
                })
            }
            None => Err(ParseError {
                line: op_line,
                col: op_col,
                kind: ParseErrorKind::UnexpectedEndOfInput {
                    expected: "integer, float, or char after '+'",
                },
            }),
        }
    }

    /// Parse `- <operand>` where `-` has already been peeked (the Minus
    /// standalone token, not the NegativeInteger/NegativeFloat token).
    fn parse_prefix_minus(&mut self) -> Result<Term, ParseError> {
        let op_tok = self.advance().unwrap(); // consume '-'
        let (op_line, op_col) = (op_tok.line, op_tok.col);
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Integer(_)) => {
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::Integer(s) => format!("-{s}"),
                    _ => unreachable!(),
                };
                parse_integer_str(&raw, t.line, t.col)
            }
            Some(TokenKind::NegativeInteger(_)) => {
                // `- -42` -> double negation -> `42`
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::NegativeInteger(s) => s[1..].to_string(), // strip leading '-'
                    _ => unreachable!(),
                };
                parse_integer_str(&raw, t.line, t.col)
            }
            Some(TokenKind::Float(_)) => {
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::Float(s) => format!("-{s}"),
                    _ => unreachable!(),
                };
                parse_float_str(&raw, t.line, t.col)
            }
            Some(TokenKind::NegativeFloat(_)) => {
                // `- -1.5` -> double negation -> `1.5`
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::NegativeFloat(s) => s[1..].to_string(),
                    _ => unreachable!(),
                };
                parse_float_str(&raw, t.line, t.col)
            }
            Some(TokenKind::CharLit(_)) => {
                let t = self.advance().unwrap();
                let cp = match t.kind {
                    TokenKind::CharLit(cp) => cp,
                    _ => unreachable!(),
                };
                // `-$a` -> -(97) -> -97 (i32 range, Term::Integer)
                let neg = -(cp as i64);
                Ok(term_from_i128(neg as i128))
            }
            Some(other) => {
                let found = format!("{other:?}");
                Err(ParseError {
                    line: op_line,
                    col: op_col,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "integer, float, or char after '-'",
                        found,
                    },
                })
            }
            None => Err(ParseError {
                line: op_line,
                col: op_col,
                kind: ParseErrorKind::UnexpectedEndOfInput {
                    expected: "integer, float, or char after '-'",
                },
            }),
        }
    }

    // -----------------------------------------------------------------------
    // Tuples: {elem, ...}
    // -----------------------------------------------------------------------

    fn parse_tuple(&mut self) -> Result<Term, ParseError> {
        self.advance(); // consume '{'
        let mut elements = Vec::new();
        loop {
            match self.peek() {
                None => {
                    return Err(ParseError {
                        line: self.last_line(),
                        col: self.last_col(),
                        kind: ParseErrorKind::UnexpectedEndOfInput {
                            expected: "'}' or element",
                        },
                    });
                }
                Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                    self.advance();
                    break;
                }
                _ => {}
            }
            elements.push(self.parse_term_expr()?);
            match self.peek() {
                Some(t) if matches!(t.kind, TokenKind::Comma) => {
                    self.advance();
                }
                Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                    self.advance();
                    break;
                }
                Some(t) => {
                    let (l, c) = (t.line, t.col);
                    let found = format!("{:?}", t.kind);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::UnexpectedToken {
                            expected: "',' or '}'",
                            found,
                        },
                    });
                }
                None => {
                    return Err(ParseError {
                        line: self.last_line(),
                        col: self.last_col(),
                        kind: ParseErrorKind::UnexpectedEndOfInput {
                            expected: "',' or '}'",
                        },
                    });
                }
            }
        }
        Ok(Term::Tuple(elements))
    }

    // -----------------------------------------------------------------------
    // Lists: [] | [elem, ...] | [elem, ... | tail]
    // -----------------------------------------------------------------------

    fn parse_list(&mut self) -> Result<Term, ParseError> {
        self.advance(); // consume '['
        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::RBracket) => {
                self.advance();
                return Ok(Term::Nil);
            }
            None => {
                return Err(ParseError {
                    line: self.last_line(),
                    col: self.last_col(),
                    kind: ParseErrorKind::UnexpectedEndOfInput {
                        expected: "']' or element",
                    },
                });
            }
            _ => {}
        }

        let mut elements = Vec::new();
        let tail;

        // Parse elements until ] or | or unexpected
        elements.push(self.parse_term_expr()?);
        loop {
            match self.peek() {
                Some(t) if matches!(t.kind, TokenKind::RBracket) => {
                    self.advance();
                    tail = Term::Nil;
                    break;
                }
                Some(t) if matches!(t.kind, TokenKind::Pipe) => {
                    self.advance();
                    tail = self.parse_term_expr()?;
                    // expect ']'
                    self.expect_kind("']'", |k| matches!(k, TokenKind::RBracket))?;
                    break;
                }
                Some(t) if matches!(t.kind, TokenKind::Comma) => {
                    self.advance();
                    elements.push(self.parse_term_expr()?);
                }
                Some(t) => {
                    let (l, c) = (t.line, t.col);
                    let found = format!("{:?}", t.kind);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::UnexpectedToken {
                            expected: "',', '|', or ']'",
                            found,
                        },
                    });
                }
                None => {
                    return Err(ParseError {
                        line: self.last_line(),
                        col: self.last_col(),
                        kind: ParseErrorKind::UnexpectedEndOfInput {
                            expected: "',', '|', or ']'",
                        },
                    });
                }
            }
        }

        Ok(cons_list(elements, tail))
    }

    // -----------------------------------------------------------------------
    // Binaries: <<seg, seg, ...>>
    // -----------------------------------------------------------------------

    fn parse_binary(&mut self) -> Result<Term, ParseError> {
        let open = self.advance().unwrap(); // consume '<<'
        let (open_line, open_col) = (open.line, open.col);

        // Empty binary <<>>
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::GtGt)) {
            self.advance();
            return Ok(Term::Binary(Vec::new()));
        }

        let mut bytes = Vec::<u8>::new();

        loop {
            // Parse one segment.
            self.parse_binary_segment(&mut bytes, open_line, open_col)?;

            match self.peek() {
                Some(t) if matches!(t.kind, TokenKind::Comma) => {
                    self.advance();
                }
                Some(t) if matches!(t.kind, TokenKind::GtGt) => {
                    self.advance();
                    break;
                }
                Some(t) => {
                    let (l, c) = (t.line, t.col);
                    let found = format!("{:?}", t.kind);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::BadBinarySegment {
                            detail: format!("unexpected token in binary: {found}"),
                        },
                    });
                }
                None => {
                    return Err(ParseError {
                        line: open_line,
                        col: open_col,
                        kind: ParseErrorKind::UnterminatedBinary,
                    });
                }
            }
        }

        Ok(Term::Binary(bytes))
    }

    /// Parse one binary segment and append its bytes to `out`.
    fn parse_binary_segment(
        &mut self,
        out: &mut Vec<u8>,
        open_line: u32,
        open_col: u32,
    ) -> Result<(), ParseError> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::StringLit(_)) => {
                let t = self.advance().unwrap();
                let seg_codepoints = match &t.kind {
                    TokenKind::StringLit(cps) => cps.clone(),
                    _ => unreachable!(),
                };
                // Check for /utf8 or /utf16 specifier
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Slash)) {
                    self.advance(); // consume '/'
                    let spec_tok = self.expect("type specifier after '/'")?;
                    match &spec_tok.kind {
                        TokenKind::Atom(s) if s == "utf8" => {
                            // UTF-8 encode each codepoint.
                            for &cp in &seg_codepoints {
                                if let Some(c) = char::from_u32(cp) {
                                    let mut buf = [0u8; 4];
                                    let s = c.encode_utf8(&mut buf);
                                    out.extend_from_slice(s.as_bytes());
                                } else {
                                    out.push((cp & 0xFF) as u8);
                                }
                            }
                        }
                        TokenKind::Atom(s) if s == "utf16" || s == "utf32" => {
                            let (l, c) = (spec_tok.line, spec_tok.col);
                            return Err(ParseError {
                                line: l,
                                col: c,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!("/{s} string specifier not supported at v0.1"),
                                },
                            });
                        }
                        other => {
                            let (l, c) = (spec_tok.line, spec_tok.col);
                            return Err(ParseError {
                                line: l,
                                col: c,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!("unsupported binary segment type: {other:?}"),
                                },
                            });
                        }
                    }
                } else {
                    // Raw bytes from the string: each codepoint 0..=255 -> one byte.
                    // Codepoints > 255 are truncated (per Erlang's latin-1 binary rule).
                    for &cp in &seg_codepoints {
                        out.push((cp & 0xFF) as u8);
                    }
                }
            }
            Some(TokenKind::Integer(_) | TokenKind::NegativeInteger(_)) => {
                let t = self.advance().unwrap();
                let (int_line, int_col) = (t.line, t.col);
                let raw = match &t.kind {
                    TokenKind::Integer(s) | TokenKind::NegativeInteger(s) => s.clone(),
                    _ => unreachable!(),
                };
                let value = parse_integer_value_i128(&raw, int_line, int_col)?;

                // Check for explicit size: Value:Size
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Colon)) {
                    self.advance(); // consume ':'
                    let size_tok = self.expect("size after ':'")?;
                    let (sl, sc) = (size_tok.line, size_tok.col);
                    let size_raw = match &size_tok.kind {
                        TokenKind::Integer(s) => s.clone(),
                        other => {
                            return Err(ParseError {
                                line: sl,
                                col: sc,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!("expected integer size, got {other:?}"),
                                },
                            });
                        }
                    };
                    let size_bits = parse_integer_value_usize(&size_raw, sl, sc)?;
                    if size_bits == 0 || size_bits % 8 != 0 {
                        return Err(ParseError {
                            line: sl,
                            col: sc,
                            kind: ParseErrorKind::BadBinarySegment {
                                detail: format!(
                                    "size {size_bits} is not a non-zero multiple of 8 bits (non-byte-aligned segments not supported at v0.1)"
                                ),
                            },
                        });
                    }
                    let n_bytes = size_bits / 8;
                    // Emit big-endian bytes.
                    let unsigned: u128 = if value < 0 {
                        // For negative values, compute two's complement.
                        let mask = if n_bytes < 16 {
                            (1u128 << (n_bytes * 8)) - 1
                        } else {
                            u128::MAX
                        };
                        (value as i128 as u128) & mask
                    } else {
                        value as u128
                    };
                    for i in (0..n_bytes).rev() {
                        out.push(((unsigned >> (i * 8)) & 0xFF) as u8);
                    }
                    // Check for type specifier after the size.
                    if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Slash)) {
                        self.advance(); // consume '/'
                        let spec_tok = self.expect("type specifier")?;
                        match &spec_tok.kind {
                            TokenKind::Atom(s)
                                if s == "big" || s == "unsigned" || s == "integer" =>
                            {
                                // Acceptable; matches the default big-endian integer
                                // encoding we already emitted above.
                            }
                            TokenKind::Atom(s) if s == "float" => {
                                // OTP erl_bits.erl:155-156 (apply_defaults): float
                                // with an explicit size uses unit 1, so the effective
                                // bit-width is size_bits.  OTP eval_bits.erl:167-168
                                // (eval_exp_field/6): `<<Val:(Size*Unit)/float>>`.
                                // Supported widths that map to IEEE 754 formats:
                                // 16-bit (half), 32-bit (single), 64-bit (double).
                                // We already wrote integer bytes above; overwrite out
                                // by draining those bytes and rewriting as float.
                                let float_val = value as f64;
                                let new_bytes: Vec<u8> = match size_bits {
                                    16 => (float_val as f32 as u16).to_be_bytes().to_vec(),
                                    32 => (float_val as f32).to_bits().to_be_bytes().to_vec(),
                                    64 => float_val.to_bits().to_be_bytes().to_vec(),
                                    _ => {
                                        let (l, c) = (spec_tok.line, spec_tok.col);
                                        return Err(ParseError {
                                            line: l,
                                            col: c,
                                            kind: ParseErrorKind::BadBinarySegment {
                                                detail: format!(
                                                    "/float requires size 16, 32, or 64 \
                                                     (got {size_bits})"
                                                ),
                                            },
                                        });
                                    }
                                };
                                // Replace the integer bytes written above with the
                                // correct float bytes.
                                let drain_start = out.len() - n_bytes;
                                out.truncate(drain_start);
                                out.extend_from_slice(&new_bytes);
                            }
                            TokenKind::Atom(s) => {
                                let (l, c) = (spec_tok.line, spec_tok.col);
                                return Err(ParseError {
                                    line: l,
                                    col: c,
                                    kind: ParseErrorKind::BadBinarySegment {
                                        detail: format!("unsupported binary type specifier '/{s}'"),
                                    },
                                });
                            }
                            other => {
                                let (l, c) = (spec_tok.line, spec_tok.col);
                                return Err(ParseError {
                                    line: l,
                                    col: c,
                                    kind: ParseErrorKind::BadBinarySegment {
                                        detail: format!("unexpected specifier {other:?}"),
                                    },
                                });
                            }
                        }
                    }
                } else if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Slash)) {
                    // Typed segment without explicit size: `<<1/float>>`,
                    // `<<1/integer>>`, `<<1/binary>>`, etc.
                    // OTP default sizes per erl_bits.erl and the OTP Reference
                    // Manual binary-syntax section:
                    //   integer  -> 8 bits  (1 byte)
                    //   float    -> 64 bits (8 bytes)
                    //   binary / bits / bitstring -> "rest" (treat as no bytes here;
                    //     file:consult/1 files virtually never use rest-binary
                    //     literals, so we emit 0 bytes for the rest case)
                    //   utf8 / utf16 / utf32 -> size encoded in spec; deferred for
                    //     utf16/utf32, utf8 handled via the string path above
                    self.advance(); // consume '/'
                    let spec_tok = self.expect("type specifier")?;
                    let (sl, sc) = (spec_tok.line, spec_tok.col);
                    match &spec_tok.kind {
                        TokenKind::Atom(s) if s == "integer" || s == "big" || s == "unsigned" => {
                            // Default integer size: 8 bits = 1 byte.
                            let wrapped = ((value % 256 + 256) % 256) as u8;
                            out.push(wrapped);
                        }
                        TokenKind::Atom(s) if s == "float" => {
                            // Default float size: 64 bits = 8 bytes, big-endian.
                            let f = value as f64;
                            let bits = f.to_bits();
                            for i in (0..8).rev() {
                                out.push(((bits >> (i * 8)) & 0xFF) as u8);
                            }
                        }
                        TokenKind::Atom(s) if s == "binary" || s == "bits" || s == "bitstring" => {
                            // OTP eval_bits.erl:169-175 (eval_exp_field/6):
                            // `eval_exp_field(Val, all, Unit, binary, _, _)` calls
                            // `bit_size(Val)`.  When Val is an integer, `bit_size/1`
                            // raises `error(badarg)`.  Silently emitting 0 bytes
                            // would fabricate a value from malformed input.
                            return Err(ParseError {
                                line: sl,
                                col: sc,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!(
                                        "/{s} requires a bitstring value, not an integer; \
                                         OTP eval_bits.erl:169-175 raises badarg here"
                                    ),
                                },
                            });
                        }
                        TokenKind::Atom(s) if s == "utf8" => {
                            // UTF-8 encode the integer value as a Unicode codepoint.
                            // Bound value to the Unicode scalar range BEFORE casting
                            // to u32; `value as u32` silently truncates values like
                            // 2^32 to 0, defeating the char::from_u32 guard below.
                            // OTP raises badarg for out-of-range values
                            // (erts/emulator/beam/erl_bits.c::erts_bs_put_utf8).
                            let in_range = (0..=0x10FFFF_i128).contains(&value);
                            let scalar = in_range.then(|| char::from_u32(value as u32)).flatten();
                            if let Some(c) = scalar {
                                let mut buf = [0u8; 4];
                                let encoded = c.encode_utf8(&mut buf);
                                out.extend_from_slice(encoded.as_bytes());
                            } else {
                                return Err(ParseError {
                                    line: sl,
                                    col: sc,
                                    kind: ParseErrorKind::BadBinarySegment {
                                        detail: format!(
                                            "value {value} is not a valid Unicode codepoint for /utf8"
                                        ),
                                    },
                                });
                            }
                        }
                        TokenKind::Atom(s) if s == "utf16" || s == "utf32" => {
                            return Err(ParseError {
                                line: sl,
                                col: sc,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!(
                                        "/{s} specifier without explicit size not supported at v0.1"
                                    ),
                                },
                            });
                        }
                        other => {
                            let spec_name = format!("{other:?}");
                            return Err(ParseError {
                                line: sl,
                                col: sc,
                                kind: ParseErrorKind::BadBinarySegment {
                                    detail: format!(
                                        "unsupported binary type specifier: {spec_name}"
                                    ),
                                },
                            });
                        }
                    }
                } else {
                    // Default: 1-byte integer segment.
                    // OTP wraps the value mod 256 for default byte segments.
                    let wrapped = ((value % 256 + 256) % 256) as u8;
                    out.push(wrapped);
                }
            }
            Some(TokenKind::GtGt) => {
                // Empty segment list -- shouldn't reach here.
            }
            Some(other) => {
                let t = self.peek().unwrap();
                let (l, c) = (t.line, t.col);
                let found = format!("{other:?}");
                return Err(ParseError {
                    line: l,
                    col: c,
                    kind: ParseErrorKind::BadBinarySegment {
                        detail: format!("unsupported binary segment: {found}"),
                    },
                });
            }
            None => {
                return Err(ParseError {
                    line: open_line,
                    col: open_col,
                    kind: ParseErrorKind::UnterminatedBinary,
                });
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Maps: #{key => value, ...}
    // -----------------------------------------------------------------------

    fn parse_map(&mut self) -> Result<Term, ParseError> {
        self.advance(); // consume '#'
        self.expect_kind("'{'", |k| matches!(k, TokenKind::LBrace))?;

        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBrace)) {
            self.advance();
            return Ok(Term::Map(Vec::new()));
        }

        let mut pairs: Vec<(Term, Term)> = Vec::new();
        let mut seen_keys: HashSet<Term> = HashSet::new();

        loop {
            let key = self.parse_term_expr()?;

            // Detect duplicate keys.
            if !seen_keys.insert(key.clone()) {
                let (line, col) = match self.peek() {
                    Some(t) => (t.line, t.col),
                    None => (self.last_line(), self.last_col()),
                };
                return Err(ParseError {
                    line,
                    col,
                    kind: ParseErrorKind::BadMapKeyDuplicate {
                        detail: format!("duplicate key {key:?}"),
                    },
                });
            }

            // Expect `=>` (assoc arrow, not `:=` update).
            match self.peek() {
                Some(t) if matches!(t.kind, TokenKind::FatArrow) => {
                    self.advance();
                }
                Some(t) if matches!(t.kind, TokenKind::ColonEq) => {
                    let (l, c) = (t.line, t.col);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::UnsupportedSyntax {
                            shape: "map update ':=' not valid in term literals",
                        },
                    });
                }
                Some(t) => {
                    let (l, c) = (t.line, t.col);
                    let found = format!("{:?}", t.kind);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::UnexpectedToken {
                            expected: "'=>'",
                            found,
                        },
                    });
                }
                None => {
                    return Err(ParseError {
                        line: self.last_line(),
                        col: self.last_col(),
                        kind: ParseErrorKind::UnexpectedEndOfInput { expected: "'=>'" },
                    });
                }
            }

            let val = self.parse_term_expr()?;
            pairs.push((key, val));

            match self.peek() {
                Some(t) if matches!(t.kind, TokenKind::Comma) => {
                    self.advance();
                }
                Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                    self.advance();
                    break;
                }
                Some(t) => {
                    let (l, c) = (t.line, t.col);
                    let found = format!("{:?}", t.kind);
                    return Err(ParseError {
                        line: l,
                        col: c,
                        kind: ParseErrorKind::UnexpectedToken {
                            expected: "',' or '}'",
                            found,
                        },
                    });
                }
                None => {
                    return Err(ParseError {
                        line: self.last_line(),
                        col: self.last_col(),
                        kind: ParseErrorKind::UnexpectedEndOfInput {
                            expected: "',' or '}'",
                        },
                    });
                }
            }
        }

        Ok(Term::Map(pairs))
    }
}

// ---------------------------------------------------------------------------
// List construction
// ---------------------------------------------------------------------------

/// Build the term for `[elements... | tail]` with OTP cons semantics.
///
/// In Erlang, `[H | T]` is a cons cell, so `[1, 2 | [3, 4]]` parses as
/// `[1 | [2 | [3, 4]]]` and yields the proper list `[1, 2, 3, 4]` -- OTP's
/// `erl_parse` flattens a list-shaped tail rather than carrying it as an
/// improper tail. A tail that is `Term::Nil` or another `Term::List` is
/// therefore spliced onto `elements`; any other tail (an integer, atom,
/// etc.) stays an improper-list tail, e.g. `[1 | 2]`.
fn cons_list(mut elements: Vec<Term>, tail: Term) -> Term {
    match tail {
        Term::Nil => Term::List {
            elements,
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: tail_elements,
            tail: tail_tail,
        } => {
            elements.extend(tail_elements);
            Term::List {
                elements,
                tail: tail_tail,
            }
        }
        other => Term::List {
            elements,
            tail: Box::new(other),
        },
    }
}

// ---------------------------------------------------------------------------
// Integer parsing helpers
// ---------------------------------------------------------------------------

/// Parse a raw integer string (possibly with leading `-`) into a `Term`.
///
/// OTP source integers are arbitrary precision: `erl_scan` calls
/// `list_to_integer/1,2` and only ever fails on `system_limit`, never on a
/// fixed-width overflow. The magnitude is therefore built into a
/// [`num_bigint::BigInt`] (which carries any number of digits) before being
/// narrowed to the smallest `Term` integer variant that holds it.
fn parse_integer_str(raw: &str, line: u32, col: u32) -> Result<Term, ParseError> {
    let value = parse_integer_value_bigint(raw, line, col)?;
    Ok(term_from_num_bigint(&value))
}

/// Parse the full signed magnitude of a source integer into a [`NumBigInt`].
///
/// Handles both plain decimal text and the `BASE#DIGITS` based form. The
/// caller's tokenizer has already stripped underscore digit separators, so
/// the digit run handed here is contiguous.
fn parse_integer_value_bigint(raw: &str, line: u32, col: u32) -> Result<NumBigInt, ParseError> {
    let negative = raw.starts_with('-');
    let s = if negative { &raw[1..] } else { raw };

    let magnitude: NumBigInt = if let Some(hash_pos) = s.find('#') {
        // Base-prefixed integer: BASE#DIGITS
        let base_str = &s[..hash_pos];
        let digits_str = &s[hash_pos + 1..];
        let base: u32 = base_str.parse().map_err(|_| ParseError {
            line,
            col,
            kind: ParseErrorKind::BadInteger {
                detail: format!("invalid base '{base_str}' in '{raw}'"),
            },
        })?;
        if !(2..=36).contains(&base) {
            return Err(ParseError {
                line,
                col,
                kind: ParseErrorKind::BadInteger {
                    detail: format!("base {base} out of range 2..=36 in '{raw}'"),
                },
            });
        }
        NumBigInt::parse_bytes(digits_str.as_bytes(), base).ok_or_else(|| ParseError {
            line,
            col,
            kind: ParseErrorKind::BadInteger {
                detail: format!("cannot parse '{digits_str}' in base {base} from '{raw}'"),
            },
        })?
    } else {
        NumBigInt::parse_bytes(s.as_bytes(), 10).ok_or_else(|| ParseError {
            line,
            col,
            kind: ParseErrorKind::BadInteger {
                detail: format!("cannot parse integer '{raw}'"),
            },
        })?
    };

    Ok(if negative { -magnitude } else { magnitude })
}

/// Parse a source integer into `i128` for the fixed-width binary-segment
/// packing path, which packs the value into a bounded byte field and so does
/// not need arbitrary precision. A magnitude beyond `i128` in that context is
/// a genuinely out-of-range binary segment value and surfaces as
/// `BadInteger`.
fn parse_integer_value_i128(raw: &str, line: u32, col: u32) -> Result<i128, ParseError> {
    let value = parse_integer_value_bigint(raw, line, col)?;
    i128::try_from(&value).map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadInteger {
            detail: format!("integer magnitude out of i128 range in '{raw}'"),
        },
    })
}

fn parse_integer_value_usize(raw: &str, line: u32, col: u32) -> Result<usize, ParseError> {
    raw.parse::<usize>().map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadInteger {
            detail: format!("cannot parse size '{raw}'"),
        },
    })
}

/// Convert an `i128` value into the appropriate `Term` variant.
pub(crate) fn term_from_i128(value: i128) -> Term {
    if (0..=255).contains(&value) {
        Term::SmallInteger(value as u8)
    } else if value >= i32::MIN as i128 && value <= i32::MAX as i128 {
        Term::Integer(value as i32)
    } else {
        // BigInt: little-endian base-256 magnitude with sign.
        // Use unsigned_abs() to handle i128::MIN without overflow.
        let (sign, magnitude) = if value < 0 {
            (Sign::Negative, value.unsigned_abs())
        } else {
            (Sign::Positive, value as u128)
        };
        let mut digits = Vec::new();
        let mut mag = magnitude;
        while mag > 0 {
            digits.push((mag & 0xFF) as u8);
            mag >>= 8;
        }
        if digits.is_empty() {
            digits.push(0);
        }
        Term::BigInt(BigInt { sign, digits })
    }
}

/// Convert a [`NumBigInt`] into the smallest [`Term`] integer variant that
/// holds it: `SmallInteger` (`0..=255`), `Integer` (`i32` range), or a
/// wire-shape [`BigInt`] (base-256 little-endian sign-magnitude) for any
/// magnitude beyond `i32`. This mirrors the variant boundaries OTP uses on
/// the wire (`SMALL_INTEGER_EXT` / `INTEGER_EXT` / `SMALL_BIG_EXT`).
fn term_from_num_bigint(value: &NumBigInt) -> Term {
    // Narrow through i128 only as a fast path for in-range values; the
    // arbitrary-precision branch handles everything beyond it.
    if let Ok(small) = i128::try_from(value)
        && (i32::MIN as i128..=i32::MAX as i128).contains(&small)
    {
        return term_from_i128(small);
    }
    // `to_bytes_le` yields the little-endian base-256 magnitude that the ETF
    // BigInt carries. `NoSign` (zero) never reaches here -- zero narrows to
    // SmallInteger above -- but normalise it to positive for completeness.
    let (num_sign, digits) = value.to_bytes_le();
    let sign = match num_sign {
        NumSign::Minus => Sign::Negative,
        NumSign::Plus | NumSign::NoSign => Sign::Positive,
    };
    Term::BigInt(BigInt { sign, digits })
}

/// Convert an unsigned `u32` codepoint into the appropriate integer `Term`.
fn integer_from_u32(cp: u32) -> Term {
    if cp <= 255 {
        Term::SmallInteger(cp as u8)
    } else if cp <= i32::MAX as u32 {
        Term::Integer(cp as i32)
    } else {
        term_from_i128(cp as i128)
    }
}

// ---------------------------------------------------------------------------
// Float parsing helpers
// ---------------------------------------------------------------------------

fn parse_float_str(raw: &str, line: u32, col: u32) -> Result<Term, ParseError> {
    let f: f64 = raw.parse().map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadFloat {
            detail: format!("cannot parse float '{raw}'"),
        },
    })?;
    if !f.is_finite() {
        return Err(ParseError {
            line,
            col,
            kind: ParseErrorKind::BadFloat {
                detail: format!("non-finite float '{raw}'"),
            },
        });
    }
    // `EtfFloat::try_from` rejects only non-finite values, which the guard
    // above has already filtered, so this conversion cannot fail here.
    let etf_float = EtfFloat::try_from(f).expect("f is finite (checked above)");
    Ok(Term::Float(etf_float))
}

// ---------------------------------------------------------------------------
// String to Term
// ---------------------------------------------------------------------------

/// Convert a vector of codepoints from a double-quoted string literal into a Term.
///
/// Each codepoint maps to the appropriate `Term` variant:
/// - 0..=255  -> `SmallInteger`
/// - 256..=i32::MAX -> `Integer`
/// - above i32 -> `BigInt`
///
/// For empty strings, returns `Term::Nil`.
/// For non-empty strings, returns `Term::List` with a `Nil` tail.
/// The ETF encoder will emit STRING_EXT for proper lists of SmallIntegers
/// up to 65535 elements, matching OTP's `erl_parse` output.
pub(crate) fn codepoints_to_term(codepoints: Vec<u32>) -> Term {
    if codepoints.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = codepoints.iter().map(|&cp| integer_from_u32(cp)).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}
