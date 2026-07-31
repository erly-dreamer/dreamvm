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
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher as _;

use erly_etf::{BigInt, BitBinary, EtfFloat, Sign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::{ParseError, ParseErrorKind};
use crate::tokenize::{Token, TokenKind, tokenize};

const MAX_NESTING_DEPTH: usize = 128;

/// Maximum effective bit length of a single sized binary segment.
///
/// `<<Value:Size/unit:Unit>>` states its own output size in source, so a
/// short literal can name an arbitrarily large binary. `<<1:100000000>>`
/// is eighteen bytes of source and 12.5 MB of output; `<<1:99999999999999999>>`
/// is twenty-three bytes and aborts the process on the allocation. The
/// `Size * Unit` `checked_mul` catches arithmetic overflow but says nothing
/// about magnitude, so it was not a bound.
///
/// One megabit -- 128 KiB of output -- is a hard cap as a correctness bound
/// (`docs/stewardship/resilience.md`), not a security limit and not a
/// performance target. It is far beyond any binary literal that appears in
/// a `.app`, `.appup`, `.rel`, `sys.config`, or `rebar.lock`; a payload
/// that size is written as a string literal, whose output is bounded by the
/// source length rather than by a number the source chose. Reaching it
/// means something upstream has gone wrong.
///
/// Deliberately stricter than OTP, which grows the binary until the VM runs
/// out of heap. The same call `erly-etf` makes with its 32 MiB
/// compressed-payload cap, and for the same reason: this crate's consumers
/// (`erly-config`, `erly-appup`, `erly-app-resource`, `erly-project-lock`,
/// `erly-relup`, `erly-release`) parse files that arrive alongside
/// third-party code.
const MAX_SEGMENT_BITS: usize = 1 << 20;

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
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Parser {
            tokens,
            pos: 0,
            depth: 0,
        }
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
        let enters_compound = matches!(
            self.peek().map(|token| &token.kind),
            Some(TokenKind::LBrace | TokenKind::LBracket | TokenKind::LtLt | TokenKind::Hash)
        );
        if enters_compound && self.depth >= MAX_NESTING_DEPTH {
            let (line, col) = self
                .peek()
                .map(|token| (token.line, token.col))
                .unwrap_or_else(|| (self.last_line(), self.last_col()));
            return Err(ParseError {
                line,
                col,
                kind: ParseErrorKind::NestingTooDeep {
                    limit: MAX_NESTING_DEPTH,
                },
            });
        }
        if enters_compound {
            self.depth += 1;
        }
        let result = self.parse_term_expr_inner();
        if enters_compound {
            self.depth -= 1;
        }
        result
    }

    fn parse_term_expr_inner(&mut self) -> Result<Term, ParseError> {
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
            TokenKind::Atom(s) | TokenKind::QuotedAtom(s) => s.as_str(),
            _ => unreachable!(),
        };
        // Reached by the unquoted-atom path: `lex_atom` does not apply the
        // 255-character cap (only `lex_quoted_atom` does), so an over-long
        // bare atom arrives here and `Atom::from_utf8` rejects it. The cap is
        // on Unicode characters, not bytes (MAX_ATOM_CHARACTERS,
        // erts/emulator/beam/atom.h); the detail matches `lex_quoted_atom`'s
        // so the two spellings of the same error read alike.
        let atom = Atom::from_utf8(name.as_bytes()).map_err(|_| ParseError {
            line: t.line,
            col: t.col,
            kind: ParseErrorKind::AtomTooLong {
                detail: format!(
                    "atom '{name}' is {} characters, max 255",
                    name.chars().count()
                ),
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
            TokenKind::Integer(s) => s.as_str(),
            _ => unreachable!(),
        };
        parse_integer_str(raw, t.line, t.col)
    }

    fn parse_negative_integer_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeInteger(s) => s.as_str(),
            _ => unreachable!(),
        };
        parse_integer_str(raw, t.line, t.col)
    }

    fn parse_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::Float(s) => s.as_str(),
            _ => unreachable!(),
        };
        parse_float_str(raw, t.line, t.col)
    }

    fn parse_negative_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeFloat(s) => s.as_str(),
            _ => unreachable!(),
        };
        parse_float_str(raw, t.line, t.col)
    }

    // -----------------------------------------------------------------------
    // Strings
    // -----------------------------------------------------------------------

    fn parse_string_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let first = match &t.kind {
            TokenKind::StringLit(cps) => cps.as_slice(),
            _ => unreachable!(),
        };
        // OTP erl_parse.yrl:619-621: adjacent whitespace-separated string
        // literals concatenate into one (`"abc" "def"` -> `"abcdef"`).
        // Whitespace-less adjacency (`"abc""def"`) is rejected by the
        // tokenizer (erl_scan.erl:1502-1505, scan_string_concat/6), so any
        // StringLit token reached here is guaranteed to be
        // whitespace-separated from its predecessor.
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::StringLit(_))) {
            return Ok(codepoints_to_term(first));
        }

        let mut codepoints = first.to_vec();
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::StringLit(_))) {
            let next = self.advance().unwrap();
            if let TokenKind::StringLit(cps) = &next.kind {
                codepoints.extend_from_slice(cps);
            }
        }
        Ok(codepoints_to_term(&codepoints))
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

        // Segments accumulate into a bit buffer, not a byte buffer: a sub-byte
        // segment (`<<5:3>>`) or a run of them (`<<1:1, 0:1, 1:1>>`) leaves the
        // buffer non-byte-aligned, and the final term is a `Term::BitBinary`.
        // A byte-aligned total collapses to `Term::Binary`.
        let mut buf = BitBuf::new();

        loop {
            // Parse one segment.
            self.parse_binary_segment(&mut buf, open_line, open_col)?;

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

        Ok(buf.into_term())
    }

    /// Parse one binary segment (`Value`, `Value:Size`, or
    /// `Value:Size/TypeSpecifierList`) and append its bits to `buf`.
    ///
    /// Construction semantics follow OTP's `eval_bits:expr_grp/3` (the
    /// evaluator `erl_parse:parse_term/1` runs over a `<<...>>` literal).
    /// Signedness (`signed` / `unsigned`) is parsed and validated but does
    /// not change the constructed bytes: a literal value is emitted as its
    /// two's-complement bit pattern regardless, so `<<-1:8>>` and
    /// `<<-1:8/signed>>` produce the same `0xFF`. Sign only matters when a
    /// segment is a *pattern* (extraction), which this construction parser
    /// never does. Endianness (`big` / `little` / `native`) and non-byte
    /// sizes are honoured; `native` resolves to the host byte order, exactly
    /// as the BEAM resolves it at compile time.
    fn parse_binary_segment(
        &mut self,
        buf: &mut BitBuf,
        open_line: u32,
        open_col: u32,
    ) -> Result<(), ParseError> {
        // ----- 1. Parse the segment value. -----
        let value = match self.peek().map(|t| &t.kind) {
            Some(TokenKind::StringLit(_)) => {
                let t = self.advance().unwrap();
                let (line, col) = (t.line, t.col);
                let cps = match &t.kind {
                    TokenKind::StringLit(cps) => cps.as_slice(),
                    _ => unreachable!(),
                };
                SegValue::Str { cps, line, col }
            }
            Some(TokenKind::Integer(_) | TokenKind::NegativeInteger(_)) => {
                let t = self.advance().unwrap();
                let (line, col) = (t.line, t.col);
                let raw = match &t.kind {
                    TokenKind::Integer(s) | TokenKind::NegativeInteger(s) => s.as_str(),
                    _ => unreachable!(),
                };
                let value = parse_integer_value_i128(raw, line, col)?;
                SegValue::Int { value, line, col }
            }
            Some(TokenKind::CharLit(_)) => {
                // `$A` in a binary is the character's codepoint as an integer
                // value, e.g. `<<$A/utf16>>` == `<<65/utf16>>`.
                let t = self.advance().unwrap();
                let (line, col) = (t.line, t.col);
                let cp = match &t.kind {
                    TokenKind::CharLit(cp) => *cp,
                    _ => unreachable!(),
                };
                SegValue::Int {
                    value: cp as i128,
                    line,
                    col,
                }
            }
            Some(TokenKind::GtGt) => {
                // Empty trailing segment (e.g. `<<1,>>`): nothing to emit.
                return Ok(());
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
        };

        // ----- 2. Optional explicit size: `Value:Size`. -----
        let size: Option<usize> = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Colon))
        {
            self.advance(); // consume ':'
            let size_tok = self.expect("size after ':'")?;
            let (sl, sc) = (size_tok.line, size_tok.col);
            let size_raw = match &size_tok.kind {
                TokenKind::Integer(s) => s.as_str(),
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
            Some(parse_integer_value_usize(size_raw, sl, sc)?)
        } else {
            None
        };

        // ----- 3. Optional type-specifier list: `/spec-spec-...`. -----
        let specs = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Slash)) {
            self.advance(); // consume '/'
            self.parse_segment_specs()?
        } else {
            SegSpecs::default()
        };

        // ----- 4. Resolve defaults, validate, and emit. -----
        emit_segment(buf, value, size, specs)
    }

    /// Parse the dash-separated `TypeSpecifierList` after a segment's `/`.
    ///
    /// The tokenizer emits each dash between specifiers as a standalone
    /// `Minus` token (`little-signed` -> `little`, `-`, `signed`), so the
    /// list is a `Minus`-separated run of specifier atoms plus the
    /// `unit:N` form. Conflicting specifiers (`big-little`,
    /// `signed-unsigned`, two type atoms) are rejected.
    fn parse_segment_specs(&mut self) -> Result<SegSpecs, ParseError> {
        let mut ty: Option<SegType> = None;
        let mut endian: Option<Endian> = None;
        // Signedness is parsed for validation only; it does not affect the
        // constructed bytes (see `parse_binary_segment` doc comment).
        let mut sign: Option<bool> = None;
        let mut unit: Option<usize> = None;

        loop {
            let tok = self.expect("binary type specifier")?;
            let (l, c) = (tok.line, tok.col);
            let name = match &tok.kind {
                TokenKind::Atom(s) => s.as_str(),
                other => {
                    return Err(bad_seg(
                        l,
                        c,
                        format!("expected binary type specifier atom, got {other:?}"),
                    ));
                }
            };
            match name {
                "integer" | "float" | "binary" | "bytes" | "bitstring" | "bits" | "utf8"
                | "utf16" | "utf32" => {
                    let new_ty = match name {
                        "integer" => SegType::Integer,
                        "float" => SegType::Float,
                        "binary" | "bytes" => SegType::Binary,
                        "bitstring" | "bits" => SegType::Bitstring,
                        "utf8" => SegType::Utf8,
                        "utf16" => SegType::Utf16,
                        "utf32" => SegType::Utf32,
                        _ => unreachable!(),
                    };
                    if ty.is_some_and(|t| t != new_ty) {
                        return Err(bad_seg(l, c, "conflicting type specifiers".to_string()));
                    }
                    ty = Some(new_ty);
                }
                "signed" => {
                    if sign == Some(false) {
                        return Err(bad_seg(
                            l,
                            c,
                            "conflicting signed/unsigned specifiers".to_string(),
                        ));
                    }
                    sign = Some(true);
                }
                "unsigned" => {
                    if sign == Some(true) {
                        return Err(bad_seg(
                            l,
                            c,
                            "conflicting signed/unsigned specifiers".to_string(),
                        ));
                    }
                    sign = Some(false);
                }
                "big" => {
                    if endian.is_some_and(|e| e != Endian::Big) {
                        return Err(bad_seg(
                            l,
                            c,
                            "conflicting endianness specifiers".to_string(),
                        ));
                    }
                    endian = Some(Endian::Big);
                }
                "little" => {
                    if endian.is_some_and(|e| e != Endian::Little) {
                        return Err(bad_seg(
                            l,
                            c,
                            "conflicting endianness specifiers".to_string(),
                        ));
                    }
                    endian = Some(Endian::Little);
                }
                "native" => {
                    if endian.is_some_and(|e| e != Endian::Native) {
                        return Err(bad_seg(
                            l,
                            c,
                            "conflicting endianness specifiers".to_string(),
                        ));
                    }
                    endian = Some(Endian::Native);
                }
                "unit" => {
                    self.expect_kind("':' after 'unit'", |k| matches!(k, TokenKind::Colon))?;
                    let n_tok = self.expect("integer after 'unit:'")?;
                    let (nl, nc) = (n_tok.line, n_tok.col);
                    let n_raw = match &n_tok.kind {
                        TokenKind::Integer(s) => s.as_str(),
                        other => {
                            return Err(bad_seg(
                                nl,
                                nc,
                                format!("expected integer after 'unit:', got {other:?}"),
                            ));
                        }
                    };
                    let n = parse_integer_value_usize(n_raw, nl, nc)?;
                    // OTP erl_bits.erl: unit must be in 1..=256.
                    if !(1..=256).contains(&n) {
                        return Err(bad_seg(nl, nc, format!("unit must be in 1..=256, got {n}")));
                    }
                    if unit.is_some() {
                        return Err(bad_seg(l, c, "duplicate 'unit' specifier".to_string()));
                    }
                    unit = Some(n);
                }
                other => {
                    return Err(bad_seg(
                        l,
                        c,
                        format!("unknown binary type specifier '{other}'"),
                    ));
                }
            }

            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Minus)) {
                self.advance(); // consume the dash between specifiers
                continue;
            }
            break;
        }

        Ok(SegSpecs {
            ty,
            endian,
            unit,
            sign,
        })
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
        let mut seen_key_hashes: HashSet<u64> = HashSet::new();
        let key_hash_state = RandomState::new();

        loop {
            let key = self.parse_term_expr()?;

            // Detect duplicate keys.
            if map_key_is_duplicate(&mut seen_key_hashes, &key_hash_state, &pairs, &key) {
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

fn map_key_is_duplicate(
    seen_hashes: &mut HashSet<u64>,
    hash_state: &RandomState,
    pairs: &[(Term, Term)],
    key: &Term,
) -> bool {
    map_key_is_duplicate_with_hash(seen_hashes, pairs, key, hash_state.hash_one(key))
}

fn map_key_is_duplicate_with_hash(
    seen_hashes: &mut HashSet<u64>,
    pairs: &[(Term, Term)],
    key: &Term,
    hash: u64,
) -> bool {
    !seen_hashes.insert(hash) && pairs.iter().any(|(existing, _)| existing == key)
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
fn cons_list(mut elements: Vec<Term>, mut tail: Term) -> Term {
    if !matches!(&tail, Term::Nil | Term::List { .. }) {
        return Term::List {
            elements,
            tail: Box::new(tail),
        };
    }

    match &mut tail {
        Term::Nil => Term::List {
            elements,
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: tail_elements,
            tail: tail_tail,
        } => {
            elements.append(tail_elements);
            Term::List {
                elements,
                tail: std::mem::replace(tail_tail, Box::new(Term::Nil)),
            }
        }
        _ => unreachable!("non-list tails returned above"),
    }
}

// ---------------------------------------------------------------------------
// Integer parsing helpers
// ---------------------------------------------------------------------------

/// Parse a raw integer string (possibly with leading `-`) into a `Term`.
///
/// OTP source integers are arbitrary precision: common values accumulate
/// directly into `i128`, while validated overflow falls back to
/// [`num_bigint::BigInt`].
fn parse_integer_str(raw: &str, line: u32, col: u32) -> Result<Term, ParseError> {
    let parsed = split_integer_text(raw, line, col)?;
    match parse_integer_i128(parsed) {
        Ok(Some(value)) => Ok(term_from_i128(value)),
        Ok(None) => {
            let value = parse_integer_value_bigint_from_parts(raw, parsed, line, col)?;
            Ok(term_from_num_bigint(&value))
        }
        Err(()) => Err(invalid_integer_digits(raw, parsed, line, col)),
    }
}

#[derive(Clone, Copy)]
struct IntegerText<'a> {
    negative: bool,
    base: u32,
    digits: &'a str,
    based: bool,
}

fn split_integer_text<'a>(
    raw: &'a str,
    line: u32,
    col: u32,
) -> Result<IntegerText<'a>, ParseError> {
    let negative = raw.starts_with('-');
    let s = if negative { &raw[1..] } else { raw };

    if let Some(hash_pos) = s.find('#') {
        let base_str = &s[..hash_pos];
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
        Ok(IntegerText {
            negative,
            base,
            digits: &s[hash_pos + 1..],
            based: true,
        })
    } else {
        Ok(IntegerText {
            negative,
            base: 10,
            digits: s,
            based: false,
        })
    }
}

/// Return `None` only when every digit is valid but the signed value exceeds
/// `i128`. Negative values accumulate by subtraction so `i128::MIN` remains
/// representable without first constructing its positive magnitude.
fn parse_integer_i128(parsed: IntegerText<'_>) -> Result<Option<i128>, ()> {
    let mut value = 0_i128;
    let mut overflowed = false;
    for byte in parsed.digits.bytes() {
        let digit = (byte as char).to_digit(parsed.base).ok_or(())? as i128;
        if overflowed {
            continue;
        }
        let next = value.checked_mul(parsed.base as i128).and_then(|value| {
            if parsed.negative {
                value.checked_sub(digit)
            } else {
                value.checked_add(digit)
            }
        });
        match next {
            Some(next) => value = next,
            None => overflowed = true,
        }
    }
    if parsed.digits.is_empty() {
        return Err(());
    }
    Ok((!overflowed).then_some(value))
}

fn parse_integer_value_bigint_from_parts(
    raw: &str,
    parsed: IntegerText<'_>,
    line: u32,
    col: u32,
) -> Result<NumBigInt, ParseError> {
    let magnitude = NumBigInt::parse_bytes(parsed.digits.as_bytes(), parsed.base)
        .ok_or_else(|| invalid_integer_digits(raw, parsed, line, col))?;
    Ok(if parsed.negative {
        -magnitude
    } else {
        magnitude
    })
}

fn invalid_integer_digits(raw: &str, parsed: IntegerText<'_>, line: u32, col: u32) -> ParseError {
    let detail = if parsed.based {
        format!(
            "cannot parse '{}' in base {} from '{raw}'",
            parsed.digits, parsed.base
        )
    } else {
        format!("cannot parse integer '{raw}'")
    };
    ParseError {
        line,
        col,
        kind: ParseErrorKind::BadInteger { detail },
    }
}

// ---------------------------------------------------------------------------
// Binary-segment construction
// ---------------------------------------------------------------------------

/// The `Type` field of a binary segment's specifier list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SegType {
    Integer,
    Float,
    Binary,
    Bitstring,
    Utf8,
    Utf16,
    Utf32,
}

/// The `Endianness` field of a binary segment's specifier list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Endian {
    Big,
    Little,
    Native,
}

/// The parsed (pre-defaulting) specifier list of one binary segment.
#[derive(Default)]
struct SegSpecs {
    ty: Option<SegType>,
    endian: Option<Endian>,
    unit: Option<usize>,
    /// `Some(true)` for `signed`, `Some(false)` for `unsigned`. Parsed for
    /// validation and conflict detection only; construction emits the
    /// two's-complement bit pattern regardless of this flag.
    sign: Option<bool>,
}

/// A binary segment's value, before size/type resolution.
enum SegValue<'a> {
    Int { value: i128, line: u32, col: u32 },
    Str { cps: &'a [u32], line: u32, col: u32 },
}

/// A bit-granular accumulator for binary construction.
///
/// Bits are packed most-significant-first: the first bit written lands in
/// bit 7 of byte 0, matching OTP's bitstring bit order. A non-byte-aligned
/// total therefore leaves `bits_in_last_byte` significant bits in the top of
/// the final byte -- exactly the [`BitBinary`] shape.
struct BitBuf {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuf {
    fn new() -> Self {
        BitBuf {
            bytes: Vec::new(),
            bit_len: 0,
        }
    }

    /// Append a single bit (only bit 0 of `bit` is used).
    fn push_bit(&mut self, bit: u8) {
        let bit_in_byte = self.bit_len % 8;
        if bit_in_byte == 0 {
            self.bytes.push(0);
        }
        if bit & 1 != 0 {
            let idx = self.bytes.len() - 1;
            self.bytes[idx] |= 1 << (7 - bit_in_byte);
        }
        self.bit_len += 1;
    }

    /// Append a full byte, MSB-first. Works at any current bit offset.
    fn push_byte(&mut self, b: u8) {
        let bit_in_byte = self.bit_len % 8;
        if bit_in_byte == 0 {
            self.bytes.push(b);
        } else {
            // The byte straddles a boundary. `bit_in_byte` bits of the last
            // byte are already used, counting down from bit 7, so the top
            // `8 - bit_in_byte` bits of `b` fill what is left of it and the
            // remaining `bit_in_byte` bits open a new one.
            let idx = self.bytes.len() - 1;
            self.bytes[idx] |= b >> bit_in_byte;
            self.bytes.push(b << (8 - bit_in_byte));
        }
        self.bit_len += 8;
    }

    /// Append the low `nbits` bits of `value` (two's complement), MSB-first.
    ///
    /// For `nbits` beyond 128 the high bits are the sign extension of `value`.
    fn push_int_be(&mut self, value: i128, nbits: usize) {
        let uval = value as u128; // two's-complement low 128 bits
        let sign_bit = if value < 0 { 1u8 } else { 0u8 };
        for i in (0..nbits).rev() {
            let bit = if i < 128 {
                ((uval >> i) & 1) as u8
            } else {
                sign_bit
            };
            self.push_bit(bit);
        }
    }

    /// Collapse to `Term::Binary` when byte-aligned, else `Term::BitBinary`.
    fn into_term(self) -> Term {
        let rem = self.bit_len % 8;
        if rem == 0 {
            Term::Binary(self.bytes)
        } else {
            let bb = BitBinary::new(self.bytes, rem as u8)
                .expect("bit_len % 8 in 1..=7 is always a valid BitBinary bit count");
            Term::BitBinary(bb)
        }
    }
}

/// Build a `BadBinarySegment` error.
fn bad_seg(line: u32, col: u32, detail: String) -> ParseError {
    ParseError {
        line,
        col,
        kind: ParseErrorKind::BadBinarySegment { detail },
    }
}

/// Name a `SegType` for error messages.
fn ty_name(ty: SegType) -> &'static str {
    match ty {
        SegType::Integer => "integer",
        SegType::Float => "float",
        SegType::Binary => "binary",
        SegType::Bitstring => "bitstring",
        SegType::Utf8 => "utf8",
        SegType::Utf16 => "utf16",
        SegType::Utf32 => "utf32",
    }
}

/// Resolve an optional endianness specifier to a big/little flag.
///
/// `native` resolves to the host byte order at compile time, mirroring how
/// the BEAM resolves `native` when it compiles a `<<...>>` literal. On the
/// little-endian targets this crate builds for (`x86_64`, `aarch64`),
/// `native` == `little`.
fn resolve_little(endian: Option<Endian>) -> bool {
    match endian.unwrap_or(Endian::Big) {
        Endian::Big => false,
        Endian::Little => true,
        Endian::Native => cfg!(target_endian = "little"),
    }
}

/// The `i`-th least-significant byte of `value` in two's complement, sign-
/// extended past the sixteen bytes an `i128` actually has.
fn int_byte_le(value: i128, i: usize) -> u8 {
    if i < 16 {
        ((value as u128) >> (i * 8)) as u8
    } else if value < 0 {
        0xFF
    } else {
        0x00
    }
}

/// Push big-endian `bytes`, reversed when `little`.
fn push_be_bytes(buf: &mut BitBuf, bytes: &[u8], little: bool) {
    if little {
        for &b in bytes.iter().rev() {
            buf.push_byte(b);
        }
    } else {
        for &b in bytes {
            buf.push_byte(b);
        }
    }
}

/// Resolve defaults and emit one segment's bits into `buf`.
fn emit_segment(
    buf: &mut BitBuf,
    value: SegValue<'_>,
    size: Option<usize>,
    specs: SegSpecs,
) -> Result<(), ParseError> {
    let SegSpecs {
        ty,
        endian,
        unit,
        sign,
    } = specs;
    // Signedness is accepted but never changes the constructed bytes.
    let _ = sign;
    match value {
        SegValue::Str { cps, line, col } => {
            emit_string_segment(buf, cps, size, ty, unit, endian, line, col)
        }
        SegValue::Int { value, line, col } => {
            emit_int_segment(buf, value, size, ty, unit, endian, line, col)
        }
    }
}

/// Resolve `Size * Unit` into the segment's effective bit length, bounded by
/// [`MAX_SEGMENT_BITS`].
///
/// The multiplication is checked for arithmetic overflow, but overflow is not
/// the interesting failure: `<<1:99999999999999999>>` multiplies cleanly and
/// then asks for 12.5 petabytes. The magnitude bound is what stops the
/// allocation, so it runs before any caller materialises bits.
fn effective_bits(sz: usize, unit: usize, line: u32, col: u32) -> Result<usize, ParseError> {
    let effective = sz
        .checked_mul(unit)
        .ok_or_else(|| bad_seg(line, col, "segment bit-size overflow".to_string()))?;
    if effective > MAX_SEGMENT_BITS {
        return Err(ParseError {
            line,
            col,
            kind: ParseErrorKind::BinarySegmentTooLarge {
                bits: effective,
                limit: MAX_SEGMENT_BITS,
            },
        });
    }
    Ok(effective)
}

/// Emit an integer-valued segment (`<<300:16/little>>`, `<<5:3>>`,
/// `<<$A/utf16>>`, `<<1/float>>`, ...).
#[allow(clippy::too_many_arguments)]
fn emit_int_segment(
    buf: &mut BitBuf,
    value: i128,
    size: Option<usize>,
    ty: Option<SegType>,
    unit: Option<usize>,
    endian: Option<Endian>,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    let ty = ty.unwrap_or(SegType::Integer);
    match ty {
        SegType::Integer => {
            // OTP erl_bits.erl check_unit: a unit with no explicit size is an
            // error for integer/float segments.
            if unit.is_some() && size.is_none() {
                return Err(bad_seg(
                    line,
                    col,
                    "unit specifier requires an explicit size for an integer segment".to_string(),
                ));
            }
            let sz = size.unwrap_or(8); // OTP default integer size: 8 bits.
            let unit = unit.unwrap_or(1); // OTP default integer unit: 1.
            let effective = effective_bits(sz, unit, line, col)?;
            emit_int_bits(buf, value, effective, resolve_little(endian), line, col)
        }
        SegType::Float => {
            if unit.is_some() && size.is_none() {
                return Err(bad_seg(
                    line,
                    col,
                    "unit specifier requires an explicit size for a float segment".to_string(),
                ));
            }
            let sz = size.unwrap_or(64); // OTP default float size: 64 bits.
            let unit = unit.unwrap_or(1);
            let effective = effective_bits(sz, unit, line, col)?;
            emit_float_bits(
                buf,
                value as f64,
                effective,
                resolve_little(endian),
                line,
                col,
            )
        }
        SegType::Binary | SegType::Bitstring => {
            // OTP eval_bits.erl: `bit_size(Val)` on an integer raises badarg.
            // Emitting anything here would fabricate a value from bad input.
            Err(bad_seg(
                line,
                col,
                format!(
                    "/{} requires a bitstring value, not an integer; \
                     OTP eval_bits.erl raises badarg here",
                    ty_name(ty)
                ),
            ))
        }
        SegType::Utf8 | SegType::Utf16 | SegType::Utf32 => {
            // OTP erl_bits.erl check_size_unit: utf types accept no size or unit.
            if size.is_some() || unit.is_some() {
                return Err(bad_seg(
                    line,
                    col,
                    format!("/{} does not accept a size or unit", ty_name(ty)),
                ));
            }
            emit_utf(buf, value, ty, resolve_little(endian), line, col)
        }
    }
}

/// Emit the low `nbits` bits of an integer value in the requested byte order.
fn emit_int_bits(
    buf: &mut BitBuf,
    value: i128,
    nbits: usize,
    little: bool,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    if nbits == 0 {
        // `<<X:0>>` contributes no bits.
        return Ok(());
    }
    if !little || nbits <= 8 {
        // Big-endian is natural MSB-first packing. Little-endian for a field
        // of 8 bits or fewer is bit-identical to big-endian (OTP places the
        // low `nbits` bits contiguously in both cases).
        buf.push_int_be(value, nbits);
    } else if nbits.is_multiple_of(8) {
        // Little-endian byte-multiple: reverse the big-endian bytes, then pack
        // them contiguously MSB-first (OTP `erts_bs_put_integer_le`).
        for i in 0..nbits / 8 {
            buf.push_byte(int_byte_le(value, i));
        }
    } else {
        // Little/native endianness with a non-byte-multiple size greater than
        // 8 bits: OTP's `restore_and_shift` bit-weaving is well-defined but
        // exotic and effectively never appears in file:consult/1 term text.
        // Deferred with a typed error rather than guessing the layout.
        return Err(bad_seg(
            line,
            col,
            format!(
                "little/native endianness with a non-byte-multiple size \
                 greater than 8 bits (got {nbits} bits) is not supported"
            ),
        ));
    }
    Ok(())
}

/// Convert an `f64` to IEEE 754 half-precision (binary16) bits, matching how
/// OTP encodes a `<<V:16/float>>` segment.
///
/// OTP narrows to a C `float` (f32) and then to `erlfp16`
/// (`FP16_FROM_FP64` in `erts/emulator/beam/erl_bits.c`), so we narrow through
/// `f as f32` first -- reproducing the two-step rounding for values that are
/// not exactly representable in f32.
///
/// The f32 -> f16 step is a standard round-to-nearest, ties-to-even
/// conversion with overflow to infinity (a finite value at or above the
/// round-to-infinity threshold, ~65520, becomes `Inf` rather than saturating
/// at the largest finite half, 65504). This matches the behaviour of the
/// running BEAM, which was verified byte-for-byte against live `erl`
/// (`<<V:16/float>>`) across a sweep of boundary and random values. NB: the
/// interpreter's `f32_to_f16` in `erl_bits.c` has an off-by-one at the
/// overflow edge (`exp > 0x1f` lets a biased exponent of exactly `0x1f`
/// through to the normal path); the JIT / hardware conversion the emulator
/// actually runs does the correct IEEE thing, which is what we match.
///
/// NaN and infinite inputs cannot arise from parsed term text (there is no
/// literal for them, and integer coercion cannot produce them), so those arms
/// exist only for totality: NaN -> a quiet NaN, +/-Inf -> +/-Inf.
fn f64_to_f16_bits(f: f64) -> u16 {
    let bits = (f as f32).to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;

    if exp == 0xff {
        // f32 Inf (mant == 0) or NaN (mant != 0).
        if mant != 0 {
            return sign | 0x7e00;
        }
        return sign | 0x7c00;
    }

    // Rebias the exponent from f32 (bias 127) to f16 (bias 15).
    let e = exp - 127 + 15;

    if e >= 0x1f {
        // At/above the f16 exponent range: overflow to infinity.
        return sign | 0x7c00;
    }

    if e <= 0 {
        // Subnormal or underflow in f16.
        if e < -10 {
            // Below half the smallest subnormal: rounds to signed zero.
            return sign;
        }
        // Restore the implicit leading 1 to form a 24-bit significand, then
        // shift into subnormal position with round-to-nearest, ties-to-even.
        let m = mant | 0x80_0000;
        let shift = (14 - e) as u32; // 14..=24
        let shifted = m >> shift;
        let round_bit = (m >> (shift - 1)) & 1;
        let sticky = u32::from(m & ((1 << (shift - 1)) - 1) != 0);
        let mut r = shifted;
        if round_bit == 1 && (sticky == 1 || (shifted & 1) == 1) {
            // A carry out of the subnormal field lands as the smallest normal
            // (exponent field 1, mantissa 0), which is the correct result.
            r += 1;
        }
        return sign | (r as u16);
    }

    // Normal in f16. Round the 23-bit significand to 10 bits, ties-to-even.
    let mut e16 = e as u32;
    let round_bit = (mant >> 12) & 1;
    let sticky = u32::from(mant & 0xfff != 0);
    let mut m10 = mant >> 13;
    if round_bit == 1 && (sticky == 1 || (m10 & 1) == 1) {
        m10 += 1;
        if m10 == 0x400 {
            // Mantissa overflow carries into the exponent.
            m10 = 0;
            e16 += 1;
            if e16 >= 0x1f {
                return sign | 0x7c00;
            }
        }
    }
    sign | ((e16 << 10) as u16) | (m10 as u16)
}

/// Emit an IEEE 754 float in the requested byte order (widths 16/32/64).
fn emit_float_bits(
    buf: &mut BitBuf,
    f: f64,
    effective: usize,
    little: bool,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    match effective {
        16 => push_be_bytes(buf, &f64_to_f16_bits(f).to_be_bytes(), little),
        32 => push_be_bytes(buf, &(f as f32).to_bits().to_be_bytes(), little),
        64 => push_be_bytes(buf, &f.to_bits().to_be_bytes(), little),
        _ => {
            return Err(bad_seg(
                line,
                col,
                format!(
                    "/float requires an effective size of 16, 32, or 64 bits (got {effective})"
                ),
            ));
        }
    }
    Ok(())
}

/// Emit a utf8/utf16/utf32 codepoint in the requested byte order.
fn emit_utf(
    buf: &mut BitBuf,
    value: i128,
    ty: SegType,
    little: bool,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    // Bound to the Unicode scalar range BEFORE the u32 cast; `value as u32`
    // would silently truncate an out-of-range value into a valid-looking one.
    let scalar = (0..=0x10FFFF_i128)
        .contains(&value)
        .then(|| char::from_u32(value as u32))
        .flatten();
    let c = scalar.ok_or_else(|| {
        bad_seg(
            line,
            col,
            format!(
                "value {value} is not a valid Unicode codepoint for /{}",
                ty_name(ty)
            ),
        )
    })?;
    match ty {
        SegType::Utf8 => {
            let mut b = [0u8; 4];
            for byte in c.encode_utf8(&mut b).as_bytes() {
                buf.push_byte(*byte);
            }
        }
        SegType::Utf16 => {
            let mut u = [0u16; 2];
            for unit in c.encode_utf16(&mut u) {
                push_be_bytes(buf, &unit.to_be_bytes(), little);
            }
        }
        SegType::Utf32 => push_be_bytes(buf, &(value as u32).to_be_bytes(), little),
        _ => unreachable!("emit_utf called with a non-utf type"),
    }
    Ok(())
}

/// Emit a charlist-string segment (`<<"text">>`, `<<"text"/utf8>>`, ...).
#[allow(clippy::too_many_arguments)]
fn emit_string_segment(
    buf: &mut BitBuf,
    cps: &[u32],
    size: Option<usize>,
    ty: Option<SegType>,
    unit: Option<usize>,
    endian: Option<Endian>,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    if size.is_some() {
        return Err(bad_seg(
            line,
            col,
            "explicit size on a string segment in a binary is not supported".to_string(),
        ));
    }
    if unit.is_some() {
        return Err(bad_seg(
            line,
            col,
            "unit specifier on a string segment is not supported".to_string(),
        ));
    }
    let little = resolve_little(endian);
    match ty {
        // Default / binary / bitstring: each codepoint's low 8 bits (Erlang's
        // latin-1 binary rule for string literals).
        None | Some(SegType::Binary) | Some(SegType::Bitstring) => {
            for &cp in cps {
                buf.push_byte((cp & 0xFF) as u8);
            }
        }
        Some(SegType::Utf8) => {
            for &cp in cps {
                emit_utf(buf, cp as i128, SegType::Utf8, little, line, col)?;
            }
        }
        Some(SegType::Utf16) => {
            for &cp in cps {
                emit_utf(buf, cp as i128, SegType::Utf16, little, line, col)?;
            }
        }
        Some(SegType::Utf32) => {
            for &cp in cps {
                emit_utf(buf, cp as i128, SegType::Utf32, little, line, col)?;
            }
        }
        Some(SegType::Integer) | Some(SegType::Float) => {
            return Err(bad_seg(
                line,
                col,
                "integer/float type specifier on a string segment is not supported".to_string(),
            ));
        }
    }
    Ok(())
}

/// Parse a source integer into `i128` for the fixed-width binary-segment
/// packing path, which packs the value into a bounded byte field and so does
/// not need arbitrary precision. A magnitude beyond `i128` in that context is
/// a genuinely out-of-range binary segment value and surfaces as
/// `BadInteger`.
fn parse_integer_value_i128(raw: &str, line: u32, col: u32) -> Result<i128, ParseError> {
    let parsed = split_integer_text(raw, line, col)?;
    parse_integer_i128(parsed)
        .map_err(|()| invalid_integer_digits(raw, parsed, line, col))?
        .ok_or_else(|| ParseError {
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
pub(crate) fn codepoints_to_term(codepoints: &[u32]) -> Term {
    if codepoints.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = codepoints.iter().map(|&cp| integer_from_u32(cp)).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

#[cfg(test)]
mod map_key_tests {
    use std::collections::HashSet;

    use erly_etf::Term;

    use super::map_key_is_duplicate_with_hash;

    #[test]
    fn exact_terms_decide_duplicate_keys_after_a_hash_collision() {
        let mut hashes = HashSet::new();
        let mut pairs = Vec::new();

        let first = Term::Binary(vec![1, 2, 3]);
        assert!(!map_key_is_duplicate_with_hash(
            &mut hashes,
            &pairs,
            &first,
            7
        ));
        pairs.push((first, Term::Nil));

        let second = Term::Binary(vec![4, 5, 6]);
        assert!(!map_key_is_duplicate_with_hash(
            &mut hashes,
            &pairs,
            &second,
            7
        ));
        pairs.push((second, Term::Nil));

        let duplicate = Term::Binary(vec![1, 2, 3]);
        assert!(map_key_is_duplicate_with_hash(
            &mut hashes,
            &pairs,
            &duplicate,
            7
        ));
    }
}

#[cfg(test)]
mod f16_tests {
    use super::f64_to_f16_bits;

    // Hand-computed IEEE 754 binary16 encodings, each confirmed against live
    // `erl` via `<<V:16/float>>`. These exercise the fractional / subnormal /
    // rounding paths that the integer-only segment parser cannot reach through
    // parse_term; the end-to-end integer path is covered in tests/unit_binaries.rs.
    #[test]
    fn one() {
        // 1.0 = 0 01111 0000000000
        assert_eq!(f64_to_f16_bits(1.0), 0x3C00);
    }

    #[test]
    fn half() {
        // 0.5 = 0 01110 0000000000
        assert_eq!(f64_to_f16_bits(0.5), 0x3800);
    }

    #[test]
    fn negative_two() {
        // -2.0 = 1 10000 0000000000
        assert_eq!(f64_to_f16_bits(-2.0), 0xC000);
    }

    #[test]
    fn max_finite() {
        // 65504.0 = 0 11110 1111111111 (largest finite binary16).
        assert_eq!(f64_to_f16_bits(65504.0), 0x7BFF);
    }

    #[test]
    fn positive_zero() {
        assert_eq!(f64_to_f16_bits(0.0), 0x0000);
    }

    #[test]
    fn negative_zero() {
        // -0.0 keeps only the sign bit.
        assert_eq!(f64_to_f16_bits(-0.0), 0x8000);
    }

    #[test]
    fn overflow_to_infinity() {
        // 1.0e5 exceeds the binary16 range and, per OTP's f32_to_f16, overflows
        // to +infinity rather than saturating.
        assert_eq!(f64_to_f16_bits(1.0e5), 0x7C00);
        assert_eq!(f64_to_f16_bits(-1.0e5), 0xFC00);
    }

    #[test]
    fn smallest_normal() {
        // 2^-14 = 0 00001 0000000000, the smallest positive normal binary16.
        assert_eq!(f64_to_f16_bits(f64::from(2.0f32.powi(-14))), 0x0400);
    }

    #[test]
    fn smallest_subnormal() {
        // 2^-24, the smallest positive subnormal binary16 = 0x0001.
        assert_eq!(f64_to_f16_bits(f64::from(2.0f32.powi(-24))), 0x0001);
    }

    #[test]
    fn underflow_to_zero() {
        // 2^-30 is far below the smallest subnormal and underflows to +0.
        assert_eq!(f64_to_f16_bits(f64::from(2.0f32.powi(-30))), 0x0000);
    }

    #[test]
    fn round_to_nearest_even() {
        // 2049.0 is not exactly representable in binary16 (11 significant bits
        // give exact integers only up to 2048); it rounds to nearest-even.
        // 2048.0 = 0x6800; the next representable step is 2 ULP = 2050.0
        // (0x6801). 2049.0 is the exact midpoint and ties down to even 2048.0.
        assert_eq!(f64_to_f16_bits(2049.0), 0x6800);
        // 2050.0 is exactly representable.
        assert_eq!(f64_to_f16_bits(2050.0), 0x6801);
        // 2051.0 rounds up to 2052.0 (0x6802).
        assert_eq!(f64_to_f16_bits(2051.0), 0x6802);
    }
}
