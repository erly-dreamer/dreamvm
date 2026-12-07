//! Term parser: `Vec<Token>` -> `Vec<Term>`.
//!
//! The grammar is recursive descent; the *implementation* keeps the input's
//! nesting on an explicit heap frame stack rather than on the native call
//! stack, so nesting is bounded by memory rather than by a constant. See
//! [`Parser::drive`].
//!
//! Entry points:
//! - [`parse_terms`]: zero or more period-terminated terms.
//! - [`parse_terms_from_binary`]: the same grammar with OTP's binary encoding scan.
//! - [`parse_term`]: exactly one period-terminated term.
//!
//! Each top-level term is terminated by `.` (period). Whitespace between
//! consecutive terms is allowed but not required. The parser rejects
//! trailing content for `parse_term`.
//!
//! Reference grammar: `lib/stdlib/src/erl_parse.yrl` term/atomic productions.

use std::borrow::Cow;

use crate::order::{CompareMode, compare_terms_exact, map_key_indices};
use crate::{BigInt, BitBinary, EtfFloat, Sign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use super::error::{ParseError, ParseErrorKind};
use super::tokenize::{FILE_ENCODING_SCAN_LIMIT, Token, TokenKind, tokenize};

/// Maximum effective bit length of a single sized binary segment.
///
/// Sized segments can expand a short literal into a large binary. Check the
/// effective size before allocating output. The per-segment cap is 128 KiB
/// of packed bits.
const MAX_SEGMENT_BITS: usize = 1 << 20;

/// Parse zero or more period-terminated Erlang terms from `bytes`.
///
/// Returns a `Vec<Term>` in source order, or a typed `ParseError` on the
/// first failure.
pub fn parse_terms(bytes: &[u8]) -> Result<Vec<Term>, ParseError> {
    parse_terms_with_encoding_scan_limit(bytes, Some(FILE_ENCODING_SCAN_LIMIT))
}

/// Parse zero or more period-terminated terms from an Erlang source binary.
///
/// Like OTP's `epp:read_encoding_from_binary/1`, this accepts an encoding
/// declaration in a comment anywhere on either of the first two lines.
pub fn parse_terms_from_binary(bytes: &[u8]) -> Result<Vec<Term>, ParseError> {
    parse_terms_with_encoding_scan_limit(bytes, None)
}

fn parse_terms_with_encoding_scan_limit(
    bytes: &[u8],
    encoding_scan_limit: Option<usize>,
) -> Result<Vec<Term>, ParseError> {
    let tokens = tokenize(bytes, encoding_scan_limit)?;
    let mut parser = Parser::new(&tokens);
    parser.parse_terms()
}

/// Parse exactly one period-terminated Erlang term from `bytes`.
///
/// Returns `ParseError` for empty input or trailing content after the
/// period. Once tokenization succeeds and the first term plus its period
/// parse, any remaining tokens are classified as trailing content at
/// their first token, without parsing them further.
pub fn parse_term(bytes: &[u8]) -> Result<Term, ParseError> {
    let tokens = tokenize(bytes, Some(FILE_ENCODING_SCAN_LIMIT))?;
    let mut parser = Parser::new(&tokens);
    if parser.peek().is_none() {
        return Err(ParseError {
            line: 1,
            col: 1,
            kind: ParseErrorKind::EmptyInput,
        });
    }
    let term = parser.parse_term_expr()?;
    parser.expect_kind("'.'", |k| matches!(k, TokenKind::Dot))?;
    match parser.peek() {
        None => Ok(term),
        // The single-term contract ends at the period. Anything after it is
        // trailing content, reported at its first token.
        Some(t) => Err(ParseError {
            line: t.line,
            col: t.col,
            kind: ParseErrorKind::TrailingContent,
        }),
    }
}

// ---------------------------------------------------------------------------
// Parser internals
// ---------------------------------------------------------------------------

/// A partially-built compound term, parked on the parser's heap frame stack
/// while its next child is parsed.
///
/// One variant per production that recursed into `parse_term_expr`:
/// `parse_tuple`, `parse_list`, `parse_map`, and `parse_binary` (whose only
/// recursive child is a nested binary segment value). Each carries exactly
/// the locals that production held across its recursive call.
enum Frame {
    Tuple(Vec<Term>),
    List(ListFrame),
    Map(MapFrame),
    Binary(BinaryFrame),
}

/// `parse_binary`'s state while a nested binary segment value is parsed:
/// the bits of the segments before it, the opener's position for an
/// unterminated-binary error, and the nested value's position for errors in
/// the segment it belongs to.
struct BinaryFrame {
    buf: BitBuf,
    open_line: u32,
    open_col: u32,
    value_line: u32,
    value_col: u32,
}

/// `parse_list`'s state across its two `parse_term_expr` calls.
///
/// `expecting_tail` is the discriminator between the two recursion points:
/// `false` while an element is being parsed, `true` while the improper tail
/// after `|` is. `closing_brackets` counts extra closing `]` delimiters owned
/// by right-nested `[a | [b | ...]]` tails coalesced into this frame.
#[derive(Default)]
struct ListFrame {
    elements: Vec<Term>,
    expecting_tail: bool,
    closing_brackets: usize,
}

/// `parse_map`'s state across its two `parse_term_expr` calls. `pending_key`
/// is the discriminator: `None` while the key is being parsed, `Some` while
/// the value is.
#[derive(Default)]
struct MapFrame {
    pairs: Vec<(Term, Term)>,
    pending_key: Option<Term>,
}

/// What [`Parser::parse_one`] produced: a finished term, or a compound that
/// still wants children.
enum ParseStep {
    Complete(Term),
    Descend(Frame),
}

/// What a frame did with the child term the driver just handed it.
enum FrameStep {
    Complete(Term),
    Descend,
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    /// The frame stack's buffer, parked here between terms so `parse_terms`
    /// reuses one allocation across every term in a multi-term file.
    /// [`Parser::parse_term_expr`] moves it out for the duration of a term.
    frames: Vec<Frame>,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Parser {
            tokens,
            pos: 0,
            frames: Vec::new(),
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
                let found = found_token(&t.kind);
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

    /// Parse one term at the cursor.
    ///
    /// Wraps [`Self::drive`] with the frame-stack buffer's lifecycle: the
    /// buffer is moved out of `self` for the duration (which keeps the
    /// driver's `&mut Frame` borrow disjoint from the `&mut self` its
    /// per-production methods need) and moved back, emptied, afterwards.
    fn parse_term_expr(&mut self) -> Result<Term, ParseError> {
        let mut frames = std::mem::take(&mut self.frames);
        let result = self.drive(&mut frames);
        // On the error paths `frames` still holds the partial compounds. Drop
        // them now rather than carrying them to the next term.
        frames.clear();
        self.frames = frames;
        result
    }

    /// Parse one term without putting its compound children on the native
    /// call stack.
    ///
    /// Parse a term by handing each finished child back to its parent frame.
    /// Nesting grows the heap frame stack and leaves the native stack flat.
    fn drive(&mut self, frames: &mut Vec<Frame>) -> Result<Term, ParseError> {
        'parse: loop {
            let mut term = match self.parse_one()? {
                ParseStep::Complete(term) => term,
                ParseStep::Descend(frame) => {
                    frames.push(frame);
                    continue;
                }
            };

            loop {
                let Some(frame) = frames.last_mut() else {
                    return Ok(term);
                };
                match self.frame_accept(frame, term)? {
                    FrameStep::Complete(parent) => {
                        frames.pop();
                        term = parent;
                    }
                    FrameStep::Descend => continue 'parse,
                }
            }
        }
    }

    /// The `term` production's dispatch. Leaf productions finish here; the
    /// compound openers hand a [`Frame`] back to the driver when they need a
    /// child term.
    fn parse_one(&mut self) -> Result<ParseStep, ParseError> {
        let t = match self.peek() {
            Some(t) => t,
            None => {
                // `parse_terms` only enters a term while `peek()` is `Some`,
                // so reaching here means input ran out *mid*-term and the
                // last token's position is always available. Reporting the
                // start of the file instead would send the reader of a
                // multi-term `sys.config` or `.appup` to the wrong place.
                return Err(ParseError {
                    line: self.last_line(),
                    col: self.last_col(),
                    kind: ParseErrorKind::UnexpectedEndOfInput { expected: "term" },
                });
            }
        };

        match &t.kind {
            TokenKind::LBrace => self.parse_tuple(),
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LtLt => self.parse_binary(),
            TokenKind::Hash => self.parse_map(),
            TokenKind::Fun => self.parse_fun_export().map(ParseStep::Complete),
            TokenKind::Atom(_) | TokenKind::QuotedAtom(_) => {
                self.parse_atom_term().map(ParseStep::Complete)
            }
            TokenKind::Integer(_) => self.parse_integer_token().map(ParseStep::Complete),
            TokenKind::NegativeInteger(_) => {
                self.parse_negative_integer_token().map(ParseStep::Complete)
            }
            TokenKind::Float(_) => self.parse_float_token().map(ParseStep::Complete),
            TokenKind::NegativeFloat(_) => {
                self.parse_negative_float_token().map(ParseStep::Complete)
            }
            TokenKind::StringLit(_) => self.parse_string_token().map(ParseStep::Complete),
            TokenKind::CharLit(_) => self.parse_char_token().map(ParseStep::Complete),
            // Unary `+`: OTP erl_parse.yrl:1974-1976 -- `+Expr` normalises to
            // the value itself for integer/float/char operands.
            TokenKind::Plus => self.parse_prefix_plus().map(ParseStep::Complete),
            // Unary `-` with whitespace before operand (`- 42`, `-$a`).
            // OTP erl_parse.yrl:1977-1979 -- `-Expr` negates integer/float/char.
            TokenKind::Minus => self.parse_prefix_minus().map(ParseStep::Complete),
            other => {
                let (line, col) = (t.line, t.col);
                let found = found_token(other);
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

    /// Hand a finished child term to the innermost open frame. Each arm is
    /// the tail of the production that had just returned from its recursive
    /// call, followed by that production's next iteration up to its next
    /// recursion point.
    fn frame_accept(&mut self, frame: &mut Frame, term: Term) -> Result<FrameStep, ParseError> {
        match frame {
            Frame::Tuple(elements) => self.tuple_accept(elements, term),
            Frame::List(f) => self.list_accept(f, term),
            Frame::Map(f) => self.map_accept(f, term),
            Frame::Binary(f) => self.binary_accept(f, term),
        }
    }

    // -----------------------------------------------------------------------
    // Atoms
    // -----------------------------------------------------------------------

    fn parse_atom_term(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        atom_from_token(t).map(Term::Atom)
    }

    // -----------------------------------------------------------------------
    // External funs
    // -----------------------------------------------------------------------

    /// `fun M:F/A` with atom `M` and `F` and an integer arity, which
    /// `erl_parse:normalise/1` turns into the external fun itself
    /// (erl_parse.yrl `normalise({'fun',_,{function,...}})`). Any other
    /// `fun` form, such as a local `fun F/A`, is not a term; neither is an
    /// arity outside `0..=255`, which `erlang:make_fun/3` rejects.
    fn parse_fun_export(&mut self) -> Result<Term, ParseError> {
        let fun = self.advance().unwrap();
        let not_a_term = || ParseError {
            line: fun.line,
            col: fun.col,
            kind: ParseErrorKind::UnsupportedSyntax {
                shape: "fun expression other than fun M:F/A",
            },
        };
        let is_atom = |k: &TokenKind| matches!(k, TokenKind::Atom(_) | TokenKind::QuotedAtom(_));
        let module = atom_from_token(self.expect_kind("module atom", is_atom)?)?;
        if self.peek().map(|t| &t.kind) != Some(&TokenKind::Colon) {
            return Err(not_a_term());
        }
        self.pos += 1;
        let function = atom_from_token(self.expect_kind("function atom", is_atom)?)?;
        self.expect_kind("`/`", |k| matches!(k, TokenKind::Slash))?;
        let arity = self.expect_kind("arity", |k| matches!(k, TokenKind::Integer(_)))?;
        let TokenKind::Integer(raw) = &arity.kind else {
            unreachable!("expect_kind matched an integer")
        };
        let arity = parse_integer_str(raw, arity.line, arity.col)?;
        let arity = crate::term_to_u64(&arity)
            .and_then(|a| u8::try_from(a).ok())
            .ok_or_else(not_a_term)?;
        Ok(Term::Export(crate::Export {
            module,
            function,
            arity,
        }))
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
        let (line, col) = numeric_error_pos(t);
        parse_integer_str(raw, line, col)
    }

    fn parse_negative_integer_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeInteger(s) => s.as_str(),
            _ => unreachable!(),
        };
        let (line, col) = numeric_error_pos(t);
        parse_integer_str(raw, line, col)
    }

    fn parse_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::Float(s) => s.as_str(),
            _ => unreachable!(),
        };
        let (line, col) = numeric_error_pos(t);
        parse_float_str(raw, line, col)
    }

    fn parse_negative_float_token(&mut self) -> Result<Term, ParseError> {
        let t = self.advance().unwrap();
        let raw = match &t.kind {
            TokenKind::NegativeFloat(s) => s.as_str(),
            _ => unreachable!(),
        };
        let (line, col) = numeric_error_pos(t);
        parse_float_str(raw, line, col)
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
        Ok(integer_from_codepoint(cp))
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
        //
        // `+x == x` for numeric operands. Every accepted operand is a leaf,
        // so each arm dispatches straight to its leaf production rather than
        // re-entering the driver.
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Integer(_)) => self.parse_integer_token(),
            Some(TokenKind::Float(_)) => self.parse_float_token(),
            Some(TokenKind::CharLit(_)) => self.parse_char_token(),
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
            Some(TokenKind::Float(_)) => {
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::Float(s) => format!("-{s}"),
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

    /// The `{` production, run up to its first recursion point. `{}` closes
    /// here; anything else asks the driver for the first element.
    ///
    /// `}` closes a tuple *only* here, before any element has been read.
    /// Once [`Self::tuple_accept`] has consumed a `,` the next element is
    /// mandatory, so `{a,}` is a syntax error -- matching
    /// `erl_parse:parse_term/1`, which answers `{error,{1,erl_parse,
    /// ["syntax error before: ","'}'"]}}` (verified on OTP 29), and
    /// matching [`Self::parse_list`] / [`Self::parse_map`], whose
    /// post-comma paths already descend unconditionally. OTP's grammar has
    /// no trailing-comma production anywhere: `tuple -> '{' '}'` and
    /// `tuple -> '{' exprs '}'`, with `exprs -> expr ',' exprs`
    /// (erl_parse.yrl).
    fn parse_tuple(&mut self) -> Result<ParseStep, ParseError> {
        self.advance(); // consume '{'
        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                self.advance();
                return Ok(ParseStep::Complete(Term::Tuple(Vec::new())));
            }
            None => {
                return Err(ParseError {
                    line: self.last_line(),
                    col: self.last_col(),
                    kind: ParseErrorKind::UnexpectedEndOfInput {
                        expected: "'}' or element",
                    },
                });
            }
            _ => {}
        }
        Ok(ParseStep::Descend(Frame::Tuple(Vec::new())))
    }

    /// The tuple loop's tail: take the element the driver parsed, read the
    /// `,` / `}` separator, then close or ask for the next element.
    fn tuple_accept(
        &mut self,
        elements: &mut Vec<Term>,
        term: Term,
    ) -> Result<FrameStep, ParseError> {
        elements.push(term);
        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::Comma) => {
                self.advance();
                Ok(FrameStep::Descend)
            }
            Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                self.advance();
                Ok(FrameStep::Complete(Term::Tuple(std::mem::take(elements))))
            }
            Some(t) => {
                let (l, c) = (t.line, t.col);
                let found = found_token(&t.kind);
                Err(ParseError {
                    line: l,
                    col: c,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "',' or '}'",
                        found,
                    },
                })
            }
            None => Err(ParseError {
                line: self.last_line(),
                col: self.last_col(),
                kind: ParseErrorKind::UnexpectedEndOfInput {
                    expected: "',' or '}'",
                },
            }),
        }
    }

    // -----------------------------------------------------------------------
    // Lists: [] | [elem, ...] | [elem, ... | tail]
    // -----------------------------------------------------------------------

    /// The `[` production, run up to its first recursion point. `[]` closes
    /// here; anything else asks the driver for the first element.
    fn parse_list(&mut self) -> Result<ParseStep, ParseError> {
        self.advance(); // consume '['
        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::RBracket) => {
                self.advance();
                return Ok(ParseStep::Complete(Term::Nil));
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
        Ok(ParseStep::Descend(Frame::List(ListFrame::default())))
    }

    /// The list loop's tail. `expecting_tail` says which of the two recursion
    /// points just returned: `false` means `term` is an element, `true` means
    /// it is the improper tail after `|`.
    fn list_accept(&mut self, f: &mut ListFrame, term: Term) -> Result<FrameStep, ParseError> {
        if f.expecting_tail {
            // The improper tail closes this list and every coalesced enclosing
            // `[head | ...]` wrapper on its matching `]`.
            for _ in 0..=f.closing_brackets {
                self.expect_kind("']'", |k| matches!(k, TokenKind::RBracket))?;
            }
            return Ok(FrameStep::Complete(cons_list(
                std::mem::take(&mut f.elements),
                term,
            )));
        }

        f.elements.push(term);
        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::RBracket) => {
                self.advance();
                for _ in 0..f.closing_brackets {
                    self.expect_kind("']'", |k| matches!(k, TokenKind::RBracket))?;
                }
                Ok(FrameStep::Complete(cons_list(
                    std::mem::take(&mut f.elements),
                    Term::Nil,
                )))
            }
            Some(t) if matches!(t.kind, TokenKind::Pipe) => {
                self.advance();
                // Coalesce right-nested `[a | [b | ...]]` directly into the
                // current frame so deep cons chains parse in O(N) time and
                // O(1) frame depth without O(N^2) tail appends.
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBracket)) {
                    self.advance();
                    match self.peek() {
                        Some(t) if matches!(t.kind, TokenKind::RBracket) => {
                            self.advance();
                            for _ in 0..=f.closing_brackets {
                                self.expect_kind("']'", |k| matches!(k, TokenKind::RBracket))?;
                            }
                            return Ok(FrameStep::Complete(cons_list(
                                std::mem::take(&mut f.elements),
                                Term::Nil,
                            )));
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
                        _ => {
                            f.closing_brackets += 1;
                            return Ok(FrameStep::Descend);
                        }
                    }
                }
                f.expecting_tail = true;
                Ok(FrameStep::Descend)
            }
            Some(t) if matches!(t.kind, TokenKind::Comma) => {
                self.advance();
                Ok(FrameStep::Descend)
            }
            Some(t) => {
                let (l, c) = (t.line, t.col);
                let found = found_token(&t.kind);
                Err(ParseError {
                    line: l,
                    col: c,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "',', '|', or ']'",
                        found,
                    },
                })
            }
            None => Err(ParseError {
                line: self.last_line(),
                col: self.last_col(),
                kind: ParseErrorKind::UnexpectedEndOfInput {
                    expected: "',', '|', or ']'",
                },
            }),
        }
    }

    // -----------------------------------------------------------------------
    // Binaries: <<seg, seg, ...>>
    // -----------------------------------------------------------------------

    /// The `<<` production, run up to its first recursion point.
    ///
    /// `<<>>` and a binary of literal segments close here. A segment whose
    /// value is itself a binary (`<<<<1,2>>/binary>>`) is the recursion
    /// point: the open binary parks in a [`Frame::Binary`] while the driver
    /// parses the inner one from its `<<`, and [`Self::binary_accept`]
    /// resumes the segment afterwards.
    fn parse_binary(&mut self) -> Result<ParseStep, ParseError> {
        let open = self.advance().unwrap(); // consume '<<'
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::GtGt)) {
            self.advance();
            return Ok(ParseStep::Complete(Term::Binary(Vec::new())));
        }
        let mut frame = BinaryFrame {
            buf: BitBuf::default(),
            open_line: open.line,
            open_col: open.col,
            value_line: open.line,
            value_col: open.col,
        };
        Ok(match self.binary_segments(&mut frame)? {
            Some(binary) => ParseStep::Complete(binary),
            None => ParseStep::Descend(Frame::Binary(frame)),
        })
    }

    /// Take a finished nested binary as the value of the segment that opened
    /// it, then continue with the rest of the segment list.
    fn binary_accept(&mut self, f: &mut BinaryFrame, term: Term) -> Result<FrameStep, ParseError> {
        let value = SegValue::Bits {
            term,
            line: f.value_line,
            col: f.value_col,
        };
        let closed = match self.finish_segment(f, value)? {
            Some(binary) => Some(binary),
            None => self.binary_segments(f)?,
        };
        Ok(match closed {
            Some(binary) => FrameStep::Complete(binary),
            None => FrameStep::Descend,
        })
    }

    /// Parse segments from the cursor until the binary closes, returning the
    /// finished binary, or until a segment value opens a nested binary,
    /// returning `None` with the cursor on that value's `<<`.
    fn binary_segments(&mut self, f: &mut BinaryFrame) -> Result<Option<Term>, ParseError> {
        loop {
            if let Some(t) = self.peek()
                && matches!(t.kind, TokenKind::LtLt)
            {
                (f.value_line, f.value_col) = (t.line, t.col);
                return Ok(None);
            }
            let value = self.parse_segment_value(f.open_line, f.open_col)?;
            if let Some(binary) = self.finish_segment(f, value)? {
                return Ok(Some(binary));
            }
        }
    }

    /// Parse a literal segment value (an integer, character, float, or
    /// string).
    fn parse_segment_value(
        &mut self,
        open_line: u32,
        open_col: u32,
    ) -> Result<SegValue<'a>, ParseError> {
        let value = match self.peek().map(|t| &t.kind) {
            Some(TokenKind::StringLit(_)) => {
                let t = self.advance().unwrap();
                let (line, col) = (t.line, t.col);
                let TokenKind::StringLit(first) = &t.kind else {
                    unreachable!()
                };
                // Adjacent string literals are one string, here as anywhere
                // (`<<"A" "B":16>>` is `<<"AB":16>>`).
                let mut cps = Cow::Borrowed(first.as_slice());
                while let Some(TokenKind::StringLit(next)) = self.peek().map(|t| &t.kind) {
                    cps.to_mut().extend_from_slice(next);
                    self.advance();
                }
                SegValue::Str { cps, line, col }
            }
            Some(TokenKind::Integer(_) | TokenKind::NegativeInteger(_)) => {
                let t = self.advance().unwrap();
                let raw = match &t.kind {
                    TokenKind::Integer(s) | TokenKind::NegativeInteger(s) => s.as_str(),
                    _ => unreachable!(),
                };
                let (err_line, err_col) = numeric_error_pos(t);
                segment_integer(raw, err_line, err_col)?
            }
            Some(TokenKind::Float(_) | TokenKind::NegativeFloat(_)) => {
                let t = self.advance().unwrap();
                let (TokenKind::Float(raw) | TokenKind::NegativeFloat(raw)) = &t.kind else {
                    unreachable!();
                };
                let (err_line, err_col) = numeric_error_pos(t);
                let value = parse_float_value(raw, err_line, err_col)?.value();
                SegValue::Float {
                    value,
                    line: t.line,
                    col: t.col,
                }
            }
            // A standalone unary sign (`+ 5`, `- 1.5`, `-$a`) applies to the
            // number literal after it (`erl_parse:normalise/1`).
            Some(TokenKind::Plus | TokenKind::Minus)
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Integer(_) | TokenKind::Float(_) | TokenKind::CharLit(_))
                ) =>
            {
                let negative = matches!(self.advance().unwrap().kind, TokenKind::Minus);
                let t = self.advance().unwrap();
                let (line, col) = (t.line, t.col);
                match &t.kind {
                    TokenKind::Integer(raw) if negative => {
                        segment_integer(&format!("-{raw}"), line, col)?
                    }
                    TokenKind::Integer(raw) => segment_integer(raw, line, col)?,
                    TokenKind::Float(raw) => {
                        let value = parse_float_value(raw, line, col)?.value();
                        SegValue::Float {
                            value: if negative { -value } else { value },
                            line,
                            col,
                        }
                    }
                    TokenKind::CharLit(cp) => SegValue::Int {
                        value: if negative {
                            -i128::from(*cp)
                        } else {
                            i128::from(*cp)
                        },
                        line,
                        col,
                    },
                    _ => unreachable!(),
                }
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
                    value: i128::from(cp),
                    line,
                    col,
                }
            }
            Some(TokenKind::GtGt) => {
                // `<<1,>>`. The empty binary is consumed before the segment
                // loop starts, so a `>>` in segment position always follows a
                // `,` and always means a trailing comma. OTP's grammar has no
                // trailing-comma production (`bin_elements -> bin_element` /
                // `bin_element ',' bin_elements`, erl_parse.yrl), and
                // `erl_parse:parse_term/1` answers `{error,{1,erl_parse,
                // ["syntax error before: ","'>>'"]}}` (verified on OTP 29).
                let t = self.peek().unwrap();
                return Err(bad_seg(
                    t.line,
                    t.col,
                    "trailing ',' before '>>'".to_string(),
                ));
            }
            Some(other) => {
                let t = self.peek().unwrap();
                let detail = format!("unsupported binary segment: {other:?}");
                return Err(bad_seg(t.line, t.col, detail));
            }
            None => {
                return Err(ParseError {
                    line: open_line,
                    col: open_col,
                    kind: ParseErrorKind::UnterminatedBinary,
                });
            }
        };
        Ok(value)
    }

    /// Parse the rest of one segment (`Value:Size/TypeSpecifierList`) and
    /// append its bits, then consume the `,` after it, returning `None`, or
    /// the closing `>>`, returning the finished binary.
    fn finish_segment(
        &mut self,
        f: &mut BinaryFrame,
        value: SegValue<'a>,
    ) -> Result<Option<Term>, ParseError> {
        let size = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Colon)) {
            self.advance(); // consume ':'
            self.parse_segment_size()?
        } else {
            SegSize::Default
        };
        let specs = if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Slash)) {
            self.advance(); // consume '/'
            self.parse_segment_specs()?
        } else {
            SegSpecs::default()
        };
        emit_segment(&mut f.buf, value, size, specs)?;

        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::Comma) => {
                self.advance();
                Ok(None)
            }
            Some(t) if matches!(t.kind, TokenKind::GtGt) => {
                self.advance();
                Ok(Some(std::mem::take(&mut f.buf).into_term()))
            }
            Some(t) => {
                let detail = format!("unexpected token in binary: {:?}", t.kind);
                Err(bad_seg(t.line, t.col, detail))
            }
            None => Err(ParseError {
                line: f.open_line,
                col: f.open_col,
                kind: ParseErrorKind::UnterminatedBinary,
            }),
        }
    }

    /// Parse the size after a segment's `:`.
    ///
    /// OTP reads an `expr_max` here and normalises it to a literal
    /// (`bit_size_expr` and `normalise/1` in `erl_parse.yrl`): an integer in
    /// any base, a character, or the atom `undefined` or `all`. Inside
    /// parentheses one unary `+` or `-` may precede a number, itself
    /// optionally parenthesized (`(+8)`, `(-0)`, `(+(8))`). A sign needs the
    /// parentheses (`<<1:-0>>` is a syntax error), and arithmetic such as
    /// `(8 + 0)` is not a literal; both are rejected, as OTP rejects them.
    fn parse_segment_size(&mut self) -> Result<SegSize, ParseError> {
        let mut parens = 0usize;
        let mut sign = None;
        loop {
            match self.peek().map(|t| &t.kind) {
                Some(TokenKind::LParen) => parens += 1,
                Some(TokenKind::Plus) if parens > 0 && sign.is_none() => sign = Some(1),
                Some(TokenKind::Minus) if parens > 0 && sign.is_none() => sign = Some(-1),
                _ => break,
            }
            self.advance();
        }

        let tok = self.expect("size after ':'")?;
        let (line, col) = (tok.line, tok.col);
        let size = match (&tok.kind, sign) {
            (TokenKind::Atom(name) | TokenKind::QuotedAtom(name), None) if name == "undefined" => {
                SegSize::Undefined
            }
            (TokenKind::Atom(name) | TokenKind::QuotedAtom(name), None) if name == "all" => {
                SegSize::All
            }
            (TokenKind::Integer(raw), _) => segment_count(
                parse_integer_value_i128(raw, line, col)? * sign.unwrap_or(1),
                line,
                col,
            )?,
            (TokenKind::NegativeInteger(raw), None) if parens > 0 => {
                segment_count(parse_integer_value_i128(raw, line, col)?, line, col)?
            }
            (TokenKind::CharLit(cp), _) => {
                segment_count(i128::from(*cp) * sign.unwrap_or(1), line, col)?
            }
            (other, _) => {
                return Err(bad_seg(
                    line,
                    col,
                    format!("expected integer size, got {other:?}"),
                ));
            }
        };
        for _ in 0..parens {
            self.expect_kind("')' after segment size", |k| matches!(k, TokenKind::RParen))?;
        }
        Ok(size)
    }

    /// Parse the dash-separated `TypeSpecifierList` after a segment's `/`.
    ///
    /// The tokenizer emits each dash between specifiers as a standalone
    /// `Minus` token (`little-signed` -> `little`, `-`, `signed`), so the
    /// list is a `Minus`-separated run of specifier atoms, bare or quoted,
    /// plus the `unit:N` form. As in `erl_bits:set_bit/1`, a field may repeat
    /// with the same value (`big-big`, `unit:2-unit:2`, `bits-binary`) but
    /// not with a different one (`big-little`, `unit:2-unit:3`,
    /// `bits-bytes`). `bytes` and `bits` are `binary` with a unit of 8 and 1.
    fn parse_segment_specs(&mut self) -> Result<SegSpecs, ParseError> {
        let mut specs = SegSpecs::default();
        // Signedness is merged for validation only; it does not affect the
        // constructed bytes (see `emit_segment`).
        let mut signed: Option<bool> = None;

        loop {
            let tok = self.expect("binary type specifier")?;
            let (l, c) = (tok.line, tok.col);
            let name = match &tok.kind {
                TokenKind::Atom(s) | TokenKind::QuotedAtom(s) => s.as_str(),
                other => {
                    return Err(bad_seg(
                        l,
                        c,
                        format!("expected binary type specifier atom, got {other:?}"),
                    ));
                }
            };
            let mut ty = |ty| merge_spec(&mut specs.ty, ty, "type", l, c);
            match name {
                "integer" => ty(SegType::Integer)?,
                "float" => ty(SegType::Float)?,
                "binary" => ty(SegType::Binary)?,
                "utf8" => ty(SegType::Utf8)?,
                "utf16" => ty(SegType::Utf16)?,
                "utf32" => ty(SegType::Utf32)?,
                "bytes" => {
                    ty(SegType::Binary)?;
                    merge_spec(&mut specs.unit, 8, "unit", l, c)?;
                }
                "bitstring" | "bits" => {
                    ty(SegType::Binary)?;
                    merge_spec(&mut specs.unit, 1, "unit", l, c)?;
                }
                "signed" => merge_spec(&mut signed, true, "signedness", l, c)?,
                "unsigned" => merge_spec(&mut signed, false, "signedness", l, c)?,
                "big" => merge_spec(&mut specs.endian, Endian::Big, "endianness", l, c)?,
                "little" => merge_spec(&mut specs.endian, Endian::Little, "endianness", l, c)?,
                "native" => merge_spec(&mut specs.endian, Endian::Native, "endianness", l, c)?,
                "unit" => {
                    self.expect_kind("':' after 'unit'", |k| matches!(k, TokenKind::Colon))?;
                    let n_tok = self.expect("integer after 'unit:'")?;
                    let (nl, nc) = (n_tok.line, n_tok.col);
                    let TokenKind::Integer(n_raw) = &n_tok.kind else {
                        return Err(bad_seg(
                            nl,
                            nc,
                            format!("expected integer after 'unit:', got {:?}", n_tok.kind),
                        ));
                    };
                    let n = parse_integer_value_i128(n_raw, nl, nc)?;
                    // OTP erl_bits.erl: unit must be in 1..=256.
                    if !(1..=256).contains(&n) {
                        return Err(bad_seg(nl, nc, format!("unit must be in 1..=256, got {n}")));
                    }
                    merge_spec(&mut specs.unit, n as usize, "unit", l, c)?;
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

        Ok(specs)
    }

    // -----------------------------------------------------------------------
    // Maps: #{key => value, ...}
    // -----------------------------------------------------------------------

    /// The `#{` production, run up to its first recursion point. `#{}` closes
    /// here; anything else asks the driver for the first key.
    fn parse_map(&mut self) -> Result<ParseStep, ParseError> {
        self.advance(); // consume '#'
        self.expect_kind("'{'", |k| matches!(k, TokenKind::LBrace))?;

        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBrace)) {
            self.advance();
            return Ok(ParseStep::Complete(Term::Map(Vec::new())));
        }

        Ok(ParseStep::Descend(Frame::Map(MapFrame::default())))
    }

    /// The map loop's body, split at its two recursion points. `pending_key`
    /// says which one just returned: `None` means `term` is the key that was
    /// parsed, `Some` means it is the value.
    fn map_accept(&mut self, f: &mut MapFrame, term: Term) -> Result<FrameStep, ParseError> {
        if f.pending_key.is_none() {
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
                    let found = found_token(&t.kind);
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

            f.pending_key = Some(term);
            return Ok(FrameStep::Descend);
        }

        let key = f.pending_key.take().expect("pending_key checked above");
        f.pairs.push((key, term));

        match self.peek() {
            Some(t) if matches!(t.kind, TokenKind::Comma) => {
                self.advance();
                Ok(FrameStep::Descend)
            }
            Some(t) if matches!(t.kind, TokenKind::RBrace) => {
                self.advance();
                let mut pairs = std::mem::take(&mut f.pairs);
                keep_last_map_values(&mut pairs);
                Ok(FrameStep::Complete(Term::Map(pairs)))
            }
            Some(t) => {
                let (l, c) = (t.line, t.col);
                let found = found_token(&t.kind);
                Err(ParseError {
                    line: l,
                    col: c,
                    kind: ParseErrorKind::UnexpectedToken {
                        expected: "',' or '}'",
                        found,
                    },
                })
            }
            None => Err(ParseError {
                line: self.last_line(),
                col: self.last_col(),
                kind: ParseErrorKind::UnexpectedEndOfInput {
                    expected: "',' or '}'",
                },
            }),
        }
    }
}

/// Keep the last association for each exact key, in source order.
fn keep_last_map_values(pairs: &mut Vec<(Term, Term)>) {
    if pairs.len() < 2 {
        return;
    }
    let order = map_key_indices(pairs, CompareMode::Exact);
    let mut keep = vec![true; pairs.len()];
    for adjacent in order.windows(2) {
        let (earlier, later) = (adjacent[0], adjacent[1]);
        if compare_terms_exact(&pairs[earlier].0, &pairs[later].0).is_eq() {
            keep[earlier] = false;
        }
    }
    let mut keep = keep.into_iter();
    pairs.retain(|_| keep.next().expect("one flag per source pair"));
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

/// The atom an `Atom` or `QuotedAtom` token spells.
fn atom_from_token(t: &Token) -> Result<Atom, ParseError> {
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
    Ok(atom)
}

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

/// The `Type` field of a binary segment's specifier list. As in `erl_bits`,
/// `bytes` and `bits` are `Binary` with a unit rather than types of their own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SegType {
    Integer,
    Float,
    Binary,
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
}

/// A binary segment's size, as written after its `:`.
#[derive(Clone, Copy)]
enum SegSize {
    /// No `:Size`; the segment type supplies the default.
    Default,
    /// A literal size, counted in units.
    Explicit(usize),
    /// `undefined`, which OTP accepts as the size of a utf segment.
    Undefined,
    /// `all`, which OTP accepts as the size of a binary segment: the whole
    /// value, as when no size is written.
    All,
}

/// A binary segment's value, before size/type resolution.
enum SegValue<'a> {
    Int {
        value: i128,
        line: u32,
        col: u32,
    },
    /// An integer beyond `i128`. Only an integer field takes one, keeping the
    /// low `Size * Unit` bits of its two's complement as OTP does. A float or
    /// utf field rejects it as out of range.
    WideInt {
        value: NumBigInt,
        line: u32,
        col: u32,
    },
    Float {
        value: f64,
        line: u32,
        col: u32,
    },
    Str {
        cps: Cow<'a, [u32]>,
        line: u32,
        col: u32,
    },
    /// A nested binary (`<<<<1,2>>/binary>>`), which only a binary field
    /// takes.
    Bits {
        term: Term,
        line: u32,
        col: u32,
    },
}

impl SegValue<'_> {
    fn position(&self) -> (u32, u32) {
        match self {
            SegValue::Int { line, col, .. }
            | SegValue::WideInt { line, col, .. }
            | SegValue::Float { line, col, .. }
            | SegValue::Str { line, col, .. }
            | SegValue::Bits { line, col, .. } => (*line, *col),
        }
    }
}

/// A bit-granular accumulator for binary construction.
///
/// Bits are packed most-significant-first: the first bit written lands in
/// bit 7 of byte 0, matching OTP's bitstring bit order. A non-byte-aligned
/// total therefore leaves `bits_in_last_byte` significant bits in the top of
/// the final byte -- exactly the [`BitBinary`] shape.
#[derive(Default)]
struct BitBuf {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuf {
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

    /// Append the first `nbits` bits of the MSB-first bitstring `bytes`.
    fn push_bits(&mut self, bytes: &[u8], nbits: usize) {
        for &b in &bytes[..nbits / 8] {
            self.push_byte(b);
        }
        for k in 0..nbits % 8 {
            self.push_bit(bytes[nbits / 8] >> (7 - k));
        }
    }

    /// Append the low `nbits` bits of an integer, MSB-first. `le` is the
    /// integer's two's complement, least significant byte first; bits past
    /// its end repeat its sign.
    fn push_int_be(&mut self, le: &[u8], nbits: usize) {
        for i in (0..nbits).rev() {
            self.push_bit(twos_complement_byte(le, i / 8) >> (i % 8));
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

/// The `i`-th least-significant byte of the two's-complement integer `le`
/// (least significant byte first), sign-extended past its end.
fn twos_complement_byte(le: &[u8], i: usize) -> u8 {
    match le.get(i) {
        Some(&b) => b,
        None if le.last().is_some_and(|b| b & 0x80 != 0) => 0xFF,
        None => 0x00,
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

/// Record one specifier field, rejecting a different value for a field the
/// list already set (`erl_bits:merge_field/3`).
fn merge_spec<T: Copy + PartialEq>(
    field: &mut Option<T>,
    value: T,
    what: &str,
    line: u32,
    col: u32,
) -> Result<(), ParseError> {
    if field.is_some_and(|old| old != value) {
        return Err(bad_seg(line, col, format!("conflicting {what} specifiers")));
    }
    *field = Some(value);
    Ok(())
}

/// Name a `SegType` for error messages.
fn ty_name(ty: SegType) -> &'static str {
    match ty {
        SegType::Integer => "integer",
        SegType::Float => "float",
        SegType::Binary => "binary",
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

/// Resolve defaults, validate, and emit one segment's bits into `buf`.
///
/// Construction follows OTP's `eval_bits:eval_field/5`, the evaluator
/// `erl_parse:parse_term/1` runs over a `<<...>>` literal, with the defaults
/// of `erl_bits:set_bit_type/2`. A string is one field per character: each
/// character is emitted as its integer value under the segment's size and
/// type, so `<<"AB":16>>` is `<<0,65,0,66>>` and `<<"AB"/binary>>` is an
/// error. An empty string still validates its field with the value `0`, so
/// `<<""/binary>>` is an error too.
///
/// Signedness (`signed` / `unsigned`) is parsed and validated but does not
/// change the constructed bytes: a literal value is emitted as its
/// two's-complement bit pattern regardless, so `<<-1:8>>` and
/// `<<-1:8/signed>>` produce the same `0xFF`. Sign only matters when a
/// segment is a *pattern* (extraction), which this construction parser
/// never does. Endianness (`big` / `little` / `native`) and non-byte sizes
/// are honoured; `native` resolves to the host byte order, exactly as the
/// BEAM resolves it at compile time.
fn emit_segment(
    buf: &mut BitBuf,
    value: SegValue<'_>,
    size: SegSize,
    specs: SegSpecs,
) -> Result<(), ParseError> {
    let SegValue::Str { cps, line, col } = value else {
        return emit_field(buf, value, size, &specs);
    };
    // The cap bounds the whole source segment, so check the expanded size of
    // every character's field before emitting any of them.
    let field_bits = match specs.ty.unwrap_or(SegType::Integer) {
        ty @ SegType::Integer => Some(sized_bits(size, specs.unit, 8, ty, line, col)?),
        ty @ SegType::Float => Some(sized_bits(size, specs.unit, 64, ty, line, col)?),
        SegType::Binary | SegType::Utf8 | SegType::Utf16 | SegType::Utf32 => None,
    };
    if let Some(field_bits) = field_bits {
        check_segment_bits(field_bits as u128 * cps.len() as u128, line, col)?;
    }
    if cps.is_empty() {
        let probe = SegValue::Int {
            value: 0,
            line,
            col,
        };
        return emit_field(&mut BitBuf::default(), probe, size, &specs);
    }
    for &cp in cps.iter() {
        let value = SegValue::Int {
            value: i128::from(cp),
            line,
            col,
        };
        emit_field(buf, value, size, &specs)?;
    }
    Ok(())
}

/// Emit one non-string field.
fn emit_field(
    buf: &mut BitBuf,
    value: SegValue<'_>,
    size: SegSize,
    specs: &SegSpecs,
) -> Result<(), ParseError> {
    let (line, col) = value.position();
    let little = resolve_little(specs.endian);
    let ty = specs.ty.unwrap_or(SegType::Integer);
    match ty {
        SegType::Integer => {
            let bits = sized_bits(size, specs.unit, 8, ty, line, col)?;
            match value {
                SegValue::Int { value, .. } => {
                    emit_int_bits(buf, &value.to_le_bytes(), bits, little);
                    Ok(())
                }
                SegValue::WideInt { value, .. } => {
                    emit_int_bits(buf, &value.to_signed_bytes_le(), bits, little);
                    Ok(())
                }
                SegValue::Float { .. } => Err(bad_seg(
                    line,
                    col,
                    "a float value requires the /float type".to_string(),
                )),
                _ => Err(bad_seg(
                    line,
                    col,
                    "an integer segment requires an integer value".to_string(),
                )),
            }
        }
        SegType::Float => {
            let bits = sized_bits(size, specs.unit, 64, ty, line, col)?;
            let value = match value {
                SegValue::Int { value, .. } => value as f64,
                SegValue::Float { value, .. } => value,
                SegValue::WideInt { value, .. } => {
                    // Rust's decimal parse rounds correctly to nearest, as
                    // OTP's `big_to_double` does, and gives infinity past
                    // `f64::MAX`, which OTP refuses as `badarg`.
                    let float = value
                        .to_string()
                        .parse::<f64>()
                        .expect("a decimal integer parses as f64");
                    if !float.is_finite() {
                        return Err(bad_seg(
                            line,
                            col,
                            format!("integer {value} is out of range for a /float segment"),
                        ));
                    }
                    float
                }
                _ => {
                    return Err(bad_seg(
                        line,
                        col,
                        "a /float segment requires a number".to_string(),
                    ));
                }
            };
            emit_float_bits(buf, value, bits, little, line, col)
        }
        SegType::Binary => {
            // OTP eval_bits.erl: `bit_size(Val)` on a non-bitstring raises
            // badarg. Emitting anything here would fabricate a value.
            let SegValue::Bits { term, .. } = value else {
                return Err(bad_seg(
                    line,
                    col,
                    "/binary requires a bitstring value; OTP eval_bits.erl raises badarg here"
                        .to_string(),
                ));
            };
            let (bytes, bit_len) = match &term {
                Term::Binary(bytes) => (bytes.as_slice(), bytes.len() * 8),
                Term::BitBinary(bb) => (
                    bb.bytes(),
                    (bb.bytes().len() - 1) * 8 + usize::from(bb.bits_in_last_byte()),
                ),
                _ => unreachable!("a nested segment value is parsed from its `<<`"),
            };
            let unit = specs.unit.unwrap_or(8);
            let bits = match size {
                SegSize::Default | SegSize::All if bit_len % unit != 0 => {
                    return Err(bad_seg(
                        line,
                        col,
                        format!("a {bit_len}-bit value is not a whole number of {unit}-bit units"),
                    ));
                }
                SegSize::Default | SegSize::All => bit_len,
                SegSize::Explicit(n) => {
                    let bits = effective_bits(n, unit, line, col)?;
                    if bits > bit_len {
                        return Err(bad_seg(
                            line,
                            col,
                            format!("the segment takes {bits} bits of a {bit_len}-bit value"),
                        ));
                    }
                    bits
                }
                SegSize::Undefined => return Err(undefined_size(line, col)),
            };
            buf.push_bits(bytes, bits);
            Ok(())
        }
        SegType::Utf8 | SegType::Utf16 | SegType::Utf32 => {
            // OTP erl_bits.erl check_size_unit: utf types accept no size or
            // unit, except an explicit `undefined` size.
            if matches!(size, SegSize::Explicit(_) | SegSize::All) || specs.unit.is_some() {
                return Err(bad_seg(
                    line,
                    col,
                    format!("/{} does not accept a size or unit", ty_name(ty)),
                ));
            }
            match value {
                SegValue::Int { value, .. } => emit_utf(buf, value, ty, little, line, col),
                SegValue::WideInt { value, .. } => Err(bad_seg(
                    line,
                    col,
                    format!(
                        "value {value} is not a valid Unicode codepoint for /{}",
                        ty_name(ty)
                    ),
                )),
                _ => Err(bad_seg(
                    line,
                    col,
                    format!("/{} requires an integer value", ty_name(ty)),
                )),
            }
        }
    }
}

/// The bit length of an integer or float field: `Size * Unit`, or the type's
/// default size when none is written. As in `erl_bits:apply_defaults/5`, a
/// unit needs an explicit size.
fn sized_bits(
    size: SegSize,
    unit: Option<usize>,
    default_bits: usize,
    ty: SegType,
    line: u32,
    col: u32,
) -> Result<usize, ParseError> {
    match size {
        SegSize::Default if unit.is_some() => Err(bad_seg(
            line,
            col,
            format!(
                "unit specifier requires an explicit size for a /{} segment",
                ty_name(ty)
            ),
        )),
        SegSize::Default => Ok(default_bits),
        SegSize::Explicit(n) => effective_bits(n, unit.unwrap_or(1), line, col),
        SegSize::Undefined => Err(undefined_size(line, col)),
        SegSize::All => Err(bad_seg(
            line,
            col,
            format!("size 'all' is not valid for a /{} segment", ty_name(ty)),
        )),
    }
}

fn undefined_size(line: u32, col: u32) -> ParseError {
    bad_seg(
        line,
        col,
        "size 'undefined' is only valid for a utf segment".to_string(),
    )
}

/// Resolve `Size * Unit` into the segment's effective bit length, bounded by
/// [`MAX_SEGMENT_BITS`].
///
/// Use a wide product so oversized requests report their effective bit count.
fn effective_bits(sz: usize, unit: usize, line: u32, col: u32) -> Result<usize, ParseError> {
    let effective = sz as u128 * unit as u128;
    check_segment_bits(effective, line, col)?;
    // Bounded by MAX_SEGMENT_BITS above, so the narrowing is exact.
    Ok(effective as usize)
}

/// Refuse a segment that expands past [`MAX_SEGMENT_BITS`].
fn check_segment_bits(bits: u128, line: u32, col: u32) -> Result<(), ParseError> {
    if bits > MAX_SEGMENT_BITS as u128 {
        return Err(ParseError {
            line,
            col,
            kind: ParseErrorKind::BinarySegmentTooLarge {
                bits,
                limit: MAX_SEGMENT_BITS,
            },
        });
    }
    Ok(())
}

/// Emit the low `nbits` bits of an integer in the requested byte order. `le`
/// is the integer's two's complement, least significant byte first.
fn emit_int_bits(buf: &mut BitBuf, le: &[u8], nbits: usize, little: bool) {
    if !little || nbits <= 8 {
        // Big-endian is natural MSB-first packing. Little-endian for a field
        // of 8 bits or fewer is bit-identical to big-endian (OTP places the
        // low `nbits` bits contiguously in both cases).
        buf.push_int_be(le, nbits);
    } else {
        // Little-endian: the whole low bytes, least significant first, then
        // the low `nbits % 8` bits of the next byte (`<<300:12/little>>` is
        // `<<44,1:4>>`).
        for i in 0..nbits / 8 {
            buf.push_byte(twos_complement_byte(le, i));
        }
        let rest = twos_complement_byte(le, nbits / 8);
        for k in (0..nbits % 8).rev() {
            buf.push_bit(rest >> k);
        }
    }
}

/// Convert an `f64` to IEEE 754 half-precision (binary16) bits, matching how
/// OTP encodes a `<<V:16/float>>` segment.
///
/// OTP converts the double directly with one round-to-nearest, ties-to-even
/// step: `FP16_FROM_FP64` in `erts/emulator/beam/erl_bits.c` is either the
/// native `_Float16` cast or its `f64_to_f16` software fallback, which
/// rounds the 53-bit significand once. Narrowing through `f32` first would
/// round twice: `1.0004882812500002` would become the exact tie
/// `1.00048828125` in `f32` and then round to even (`<<60,0>>`), where OTP
/// gives `<<60,1>>`. A finite value at or above the round-to-infinity
/// threshold (65520) becomes `Inf` rather than saturating at the largest
/// finite half, 65504.
///
/// NaN and infinite inputs cannot arise from parsed term text (there is no
/// literal for them, and integer coercion cannot produce them), so those arms
/// exist only for totality: NaN -> a quiet NaN, +/-Inf -> +/-Inf.
fn f64_to_f16_bits(f: f64) -> u16 {
    let bits = f.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let mant = bits & ((1 << 52) - 1);

    if exp == 0x7ff {
        // Inf (mant == 0) or NaN (mant != 0).
        if mant != 0 {
            return sign | 0x7e00;
        }
        return sign | 0x7c00;
    }

    // Rebias the exponent from f64 (bias 1023) to f16 (bias 15).
    let e = exp - 1023 + 15;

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
        // Restore the implicit leading 1 to form a 53-bit significand, then
        // shift into subnormal position with round-to-nearest, ties-to-even.
        let m = mant | (1 << 52);
        let shift = (43 - e) as u32; // 43..=53
        let shifted = m >> shift;
        let round_bit = (m >> (shift - 1)) & 1;
        let sticky = m & ((1 << (shift - 1)) - 1) != 0;
        let mut r = shifted;
        if round_bit == 1 && (sticky || (shifted & 1) == 1) {
            // A carry out of the subnormal field lands as the smallest normal
            // (exponent field 1, mantissa 0), which is the correct result.
            r += 1;
        }
        return sign | (r as u16);
    }

    // Normal in f16. Round the 52-bit significand to 10 bits, ties-to-even.
    let mut e16 = e as u16;
    let round_bit = (mant >> 41) & 1;
    let sticky = mant & ((1 << 41) - 1) != 0;
    let mut m10 = (mant >> 42) as u16;
    if round_bit == 1 && (sticky || (m10 & 1) == 1) {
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
    sign | (e16 << 10) | m10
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

/// An integer segment value: `i128` when it fits, else arbitrary precision.
/// A short description of the token in an `UnexpectedToken` `found` field.
///
/// Literal tokens are named by their kind without copying the value, so a
/// diagnostic stays small however large the literal is; punctuation and
/// keyword tokens carry no payload and keep their token names.
fn found_token(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Atom(_) => "atom".to_string(),
        TokenKind::QuotedAtom(_) => "quoted atom".to_string(),
        TokenKind::Reserved(word) => format!("reserved word `{word}`"),
        TokenKind::Integer(_) => "integer literal".to_string(),
        TokenKind::NegativeInteger(_) => "negative integer literal".to_string(),
        TokenKind::Float(_) => "float literal".to_string(),
        TokenKind::NegativeFloat(_) => "negative float literal".to_string(),
        TokenKind::StringLit(_) => "string literal".to_string(),
        TokenKind::CharLit(_) => "char literal".to_string(),
        other => format!("{other:?}"),
    }
}

/// The position a numeric conversion failure on `t` is reported at.
///
/// A fused negative token (`-2#2`) records the sign's column, but OTP
/// scans `-` as its own punctuation token and blames the digits where its
/// scan failed (`erl_scan:string("-2#2.", {1,1})` answers
/// `{illegal,integer}` at `{1,2}` on OTP 29.1.2), so the digits start one
/// column in. Plain tokens report at their own start.
fn numeric_error_pos(t: &Token) -> (u32, u32) {
    match t.kind {
        TokenKind::NegativeInteger(_) | TokenKind::NegativeFloat(_) => (t.line, t.col + 1),
        _ => (t.line, t.col),
    }
}

fn segment_integer<'a>(raw: &str, line: u32, col: u32) -> Result<SegValue<'a>, ParseError> {
    let parsed = split_integer_text(raw, line, col)?;
    match parse_integer_i128(parsed) {
        Ok(Some(value)) => Ok(SegValue::Int { value, line, col }),
        Ok(None) => Ok(SegValue::WideInt {
            value: parse_integer_value_bigint_from_parts(raw, parsed, line, col)?,
            line,
            col,
        }),
        Err(()) => Err(invalid_integer_digits(raw, parsed, line, col)),
    }
}

/// An explicit segment size, which must be a non-negative count.
fn segment_count(size: i128, line: u32, col: u32) -> Result<SegSize, ParseError> {
    if size < 0 {
        return Err(bad_seg(
            line,
            col,
            format!("segment size must not be negative, got {size}"),
        ));
    }
    let size = usize::try_from(size).map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadInteger {
            detail: format!("segment size {size} is out of range"),
        },
    })?;
    Ok(SegSize::Explicit(size))
}

/// Parse a source integer (in any base) into `i128` for a segment size or
/// unit. A magnitude beyond `i128` surfaces as `BadInteger`.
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

/// Convert a [`NumBigInt`] that surfaced from `i128` overflow during
/// integer parsing into a wire-shape [`BigInt`] (base-256 little-endian
/// sign-magnitude). The sole caller reaches here only after
/// [`parse_integer_i128`] reported the overflow, so no narrowing back to
/// `SmallInteger` / `Integer` is attempted; this mirrors the variant OTP
/// uses on the wire (`SMALL_BIG_EXT` / `LARGE_BIG_EXT`) for magnitudes of
/// that width.
fn term_from_num_bigint(value: &NumBigInt) -> Term {
    let (num_sign, digits) = value.to_bytes_le();
    let sign = match num_sign {
        NumSign::Minus => Sign::Negative,
        NumSign::Plus | NumSign::NoSign => Sign::Positive,
    };
    Term::BigInt(BigInt { sign, digits })
}

/// Convert a character or string-literal codepoint into an integer `Term`.
///
/// The tokenizer only produces Unicode scalar values (at most `0x10FFFF`),
/// so every codepoint fits `Term::Integer`.
fn integer_from_codepoint(cp: u32) -> Term {
    match u8::try_from(cp) {
        Ok(byte) => Term::SmallInteger(byte),
        Err(_) => Term::Integer(i32::try_from(cp).expect("a Unicode scalar value fits i32")),
    }
}

// ---------------------------------------------------------------------------
// Float parsing helpers
// ---------------------------------------------------------------------------

fn parse_float_str(raw: &str, line: u32, col: u32) -> Result<Term, ParseError> {
    parse_float_value(raw, line, col).map(Term::Float)
}

fn parse_float_value(raw: &str, line: u32, col: u32) -> Result<EtfFloat, ParseError> {
    let f: f64 = raw.parse().map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadFloat {
            detail: format!("cannot parse float '{raw}'"),
        },
    })?;
    EtfFloat::try_from(f).map_err(|_| ParseError {
        line,
        col,
        kind: ParseErrorKind::BadFloat {
            detail: format!("non-finite float '{raw}'"),
        },
    })
}

// ---------------------------------------------------------------------------
// String to Term
// ---------------------------------------------------------------------------

/// Convert a vector of codepoints from a double-quoted string literal into a Term.
///
/// Each codepoint maps to the appropriate `Term` variant:
/// - 0..=255  -> `SmallInteger`
/// - 256..=0x10FFFF -> `Integer`
///
/// For empty strings, returns `Term::Nil`.
/// For non-empty strings, returns `Term::List` with a `Nil` tail.
///
/// This normalization is the parser's own concern; how the ETF encoder
/// later serializes the resulting list (e.g. STRING_EXT) is decided by
/// the encoder.
pub(crate) fn codepoints_to_term(codepoints: &[u32]) -> Term {
    if codepoints.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = codepoints
        .iter()
        .map(|&cp| integer_from_codepoint(cp))
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

#[cfg(test)]
mod f16_tests {
    use super::f64_to_f16_bits;

    // Hand-computed IEEE 754 binary16 encodings, each confirmed against live
    // `erl` via `<<V:16/float>>`. The end-to-end paths through `parse_term`
    // are covered in tests/suite/consult_unit_binaries.rs.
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
        // 1.0e5 exceeds the binary16 range and, as in OTP, overflows to
        // +infinity rather than saturating.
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
