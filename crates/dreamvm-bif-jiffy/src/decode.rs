//! Decode JSON to EJSON terms for `jiffy:decode/1,2`, using a resumable
//! byte parser that can stop and resume across scheduler reductions.
//!
//! The decoder is an explicit byte parser. It keeps container state and
//! partially built DREAM terms in its continuation, so a scheduled decode can
//! stop after a configured amount of work and resume without scanning the
//! prefix again. Object order and duplicate keys are preserved until the
//! selected jiffy object option is applied.

use std::collections::hash_map::RandomState;
use std::str::FromStr;

use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
use dreamvm_term::{ReprView, Term};
use hashbrown::HashSet;
use num_bigint::BigInt as NumBigInt;

use crate::jiffy_error;
use crate::options::DecodeOptions;

/// Reduction cost for `jiffy:decode/1,2`.
pub const DECODE_COST: u32 = 10;

/// Decode with default options (`jiffy:decode/1`).
///
/// # Errors
///
/// Raises `error:function_clause` when `term` is not `iolist() | binary()`,
/// and `error:{Position, Atom}` for malformed JSON, matching jiffy's own
/// faults.
pub fn decode_default(term: Term) -> Result<Term, Exception> {
    decode_with(term, DecodeOptions::default())
}

/// Decode synchronously under the given options.
///
/// # Errors
///
/// The same faults as [`decode_default`]: `error:function_clause` for a
/// non-iodata argument, `error:{Position, Atom}` for malformed JSON.
pub fn decode_with(term: Term, opts: DecodeOptions) -> Result<Term, Exception> {
    let mut continuation = DecodeContinuation::new(term, opts)?;
    loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { .. } => {}
            YieldingBifStep::Complete { result, .. } => return result,
        }
    }
}

/// Start a scheduled decode, returning a continuation when one slice is not
/// enough to finish.
///
/// # Errors
///
/// Returns [`Err`] only for a fault raised while building the continuation,
/// which is `error:function_clause` for a non-iodata argument. A fault raised
/// by the parse itself arrives as [`NativeOutcome::Except`] inside [`Ok`],
/// because by then the BIF has already been scheduled.
pub fn start(term: Term, opts: DecodeOptions) -> Result<NativeOutcome, Exception> {
    let mut continuation = Box::new(DecodeContinuation::new(term, opts)?);
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            Ok(NativeOutcome::Yielding(continuation))
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            Ok(match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            })
        }
    }
}

struct DecodeContinuation {
    input: Term,
    flatten: Option<FlattenState>,
    opts: DecodeOptions,
    parser: Parser,
}

impl DecodeContinuation {
    fn new(input: Term, opts: DecodeOptions) -> Result<Self, Exception> {
        let flatten = match input.view() {
            ReprView::Binary(_) => None,
            ReprView::Cons(_, _) | ReprView::Nil => Some(FlattenState::new(input.clone())),
            _ => return Err(jiffy_error::function_clause()),
        };
        Ok(Self {
            input,
            flatten,
            opts,
            parser: Parser::default(),
        })
    }

    fn reductions_for(&self, work: usize) -> u32 {
        let per_red = self.opts.bytes_per_red.max(1) as usize;
        work.div_ceil(per_red)
            .clamp(1, 4_000)
            .try_into()
            .expect("bounded to one scheduler slice")
    }
}

impl YieldingBifContinuation for DecodeContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let bytes_per_red = self.opts.bytes_per_red.max(1) as usize;
        let limit = bytes_per_red.saturating_mul(4_000);
        let mut work = 0usize;
        if let Some(flatten) = &mut self.flatten {
            let (progress, completed) = flatten.drive(limit);
            match progress {
                Ok(false) => {
                    return YieldingBifStep::Yielded {
                        reductions: self.reductions_for(completed),
                    };
                }
                Ok(true) => {
                    work = completed;
                    let bytes = std::mem::take(&mut flatten.bytes);
                    self.input = Term::binary(bytes);
                    self.flatten = None;
                }
                Err(exception) => {
                    return YieldingBifStep::Complete {
                        result: Err(exception),
                        reductions: self.reductions_for(completed),
                    };
                }
            }
        }
        if work >= limit {
            return YieldingBifStep::Yielded {
                reductions: self.reductions_for(work),
            };
        }
        let bytes = match self.input.view() {
            ReprView::Binary(bytes) => bytes,
            _ => unreachable!("decode input was normalized to a binary"),
        };
        let (progress, parsed) = self.parser.drive(bytes, &self.opts, limit - work);
        work = work.saturating_add(parsed);
        let reductions = self.reductions_for(work);
        match progress {
            Progress::Yielded => YieldingBifStep::Yielded { reductions },
            Progress::Complete(result) => YieldingBifStep::Complete { result, reductions },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        let mut roots = Vec::with_capacity(self.term_root_count());
        roots.push(&mut self.input);
        roots.push(&mut self.opts.null_term);
        if let Some(flatten) = &mut self.flatten {
            flatten.roots_mut(&mut roots);
        }
        self.parser.roots_mut(&mut roots);
        Box::new(roots.into_iter())
    }

    fn term_root_count(&self) -> usize {
        2 + self.flatten.as_ref().map_or(0, FlattenState::root_count) + self.parser.root_count()
    }
}

struct FlattenState {
    stack: Vec<IodataPiece>,
    bytes: Vec<u8>,
}

struct IodataPiece {
    term: Term,
    position: IodataPosition,
    offset: usize,
}

#[derive(Clone, Copy)]
enum IodataPosition {
    Element,
    Tail,
}

impl FlattenState {
    fn new(term: Term) -> Self {
        Self {
            stack: vec![IodataPiece {
                term,
                position: IodataPosition::Tail,
                offset: 0,
            }],
            bytes: Vec::new(),
        }
    }

    fn drive(&mut self, limit: usize) -> (Result<bool, Exception>, usize) {
        let mut work = 0usize;
        while work < limit {
            let Some(mut piece) = self.stack.pop() else {
                return (Ok(true), work);
            };
            match piece.term.view() {
                ReprView::Binary(bytes) => {
                    let count = (bytes.len() - piece.offset).min(limit - work);
                    self.bytes
                        .extend_from_slice(&bytes[piece.offset..piece.offset + count]);
                    piece.offset += count;
                    work += count;
                    if piece.offset < bytes.len() {
                        self.stack.push(piece);
                    }
                }
                ReprView::Nil => work += 1,
                ReprView::Int(byte)
                    if matches!(piece.position, IodataPosition::Element)
                        && (0..=255).contains(&byte) =>
                {
                    self.bytes.push(byte as u8);
                    work += 1;
                }
                ReprView::Cons(head, tail) => {
                    self.stack.push(IodataPiece {
                        term: tail.clone(),
                        position: IodataPosition::Tail,
                        offset: 0,
                    });
                    self.stack.push(IodataPiece {
                        term: head.clone(),
                        position: IodataPosition::Element,
                        offset: 0,
                    });
                    work += 1;
                }
                _ => return (Err(jiffy_error::badarg()), work.saturating_add(1)),
            }
        }
        (Ok(self.stack.is_empty()), work)
    }

    fn root_count(&self) -> usize {
        self.stack.len()
    }

    fn roots_mut<'a>(&'a mut self, roots: &mut Vec<&'a mut Term>) {
        roots.extend(self.stack.iter_mut().map(|piece| &mut piece.term));
    }
}

enum Progress {
    Yielded,
    Complete(Result<Term, Exception>),
}

#[derive(Default)]
struct Parser {
    index: usize,
    frames: Vec<Frame>,
    top_value: Option<Term>,
    active: Option<Active>,
}

enum Frame {
    Array {
        items: Vec<Term>,
        state: ArrayState,
    },
    Object {
        pairs: Vec<(Term, Term)>,
        key: Option<Term>,
        state: ObjectState,
    },
}

#[derive(Clone, Copy)]
enum ArrayState {
    FirstValue,
    NextValue,
    CommaOrEnd,
}

#[derive(Clone, Copy)]
enum ObjectState {
    FirstKey,
    NextKey,
    Colon,
    Value,
    CommaOrEnd,
}

enum Active {
    String(StringToken),
    Number(NumberToken),
    Literal(LiteralToken),
    BuildArray {
        items: Vec<Term>,
        tail: Term,
    },
    BuildObject {
        pairs: Vec<(Term, Term)>,
        tail: Term,
        seen: Option<SeenKeys>,
    },
    BuildMap {
        pairs: Vec<(Term, Term)>,
    },
    Trailer {
        value: Term,
        bytes: Vec<u8>,
    },
}

type SeenKeys = HashSet<Vec<u8>, RandomState>;

#[derive(Clone, Copy)]
enum StringRole {
    Value,
    Key,
}

struct StringToken {
    role: StringRole,
    bytes: Vec<u8>,
    state: StringState,
}

enum StringState {
    Normal,
    Escape {
        slash: usize,
    },
    Unicode {
        first_hex: usize,
        digits: u8,
        value: u32,
    },
    LowSlash {
        high: u32,
        at: usize,
    },
    LowU {
        high: u32,
        at: usize,
    },
    LowUnicode {
        high: u32,
        first_hex: usize,
        digits: u8,
        value: u32,
    },
    Utf8 {
        start: usize,
        remaining: u8,
        first_min: u8,
        first_max: u8,
        first: bool,
    },
}

struct LiteralToken {
    start: usize,
    expected: &'static [u8],
    next: usize,
    value: LiteralValue,
}

enum LiteralValue {
    Null,
    True,
    False,
}

struct NumberToken {
    bytes: Vec<u8>,
    phase: NumberPhase,
}

#[derive(Clone, Copy)]
enum NumberPhase {
    Sign,
    Zero { at: usize },
    Integer,
    Dot,
    Fraction,
    Exponent,
    ExponentSign,
    ExponentDigits,
}

#[derive(Clone, Copy)]
enum Expectation {
    Value,
    ArrayValue { may_close: bool },
    ArrayComma,
    ObjectKey { may_close: bool },
    ObjectColon,
    ObjectValue,
    ObjectComma,
    Done,
}

impl Parser {
    fn drive(&mut self, input: &[u8], opts: &DecodeOptions, limit: usize) -> (Progress, usize) {
        let mut work = 0usize;
        loop {
            if work >= limit {
                return (Progress::Yielded, work);
            }

            if let Some(active) = self.active.take() {
                match self.step_active(active, input, opts, limit, &mut work) {
                    Ok(Some(result)) => return (Progress::Complete(result), work),
                    Ok(None) => continue,
                    Err(exception) => return (Progress::Complete(Err(exception)), work),
                }
            }

            if self.index >= input.len() {
                return (Progress::Complete(self.finish_at_eof()), work);
            }

            let byte = input[self.index];
            let expectation = self.expectation();
            if is_whitespace(byte) {
                self.index += 1;
                work += 1;
                continue;
            }

            let outcome = match expectation {
                Expectation::Value | Expectation::ObjectValue => {
                    self.start_value(byte, input, &mut work)
                }
                Expectation::ArrayValue { may_close } => {
                    if byte == b']' {
                        if may_close {
                            self.index += 1;
                            work += 1;
                            self.close_array()
                        } else {
                            Err(jiffy_error::invalid_json((self.index + 1) as i64))
                        }
                    } else {
                        self.start_value(byte, input, &mut work)
                    }
                }
                Expectation::ArrayComma => match byte {
                    b',' => {
                        self.index += 1;
                        work += 1;
                        if let Some(Frame::Array { state, .. }) = self.frames.last_mut() {
                            *state = ArrayState::NextValue;
                        }
                        Ok(())
                    }
                    b']' => {
                        self.index += 1;
                        work += 1;
                        self.close_array()
                    }
                    _ => Err(jiffy_error::invalid_json((self.index + 1) as i64)),
                },
                Expectation::ObjectKey { may_close } => {
                    if byte == b'}' {
                        if may_close {
                            self.index += 1;
                            work += 1;
                            self.close_object(opts)
                        } else {
                            Err(jiffy_error::invalid_json((self.index + 1) as i64))
                        }
                    } else if byte == b'"' {
                        self.index += 1;
                        work += 1;
                        self.active = Some(Active::String(StringToken {
                            role: StringRole::Key,
                            bytes: Vec::new(),
                            state: StringState::Normal,
                        }));
                        Ok(())
                    } else {
                        Err(jiffy_error::invalid_json((self.index + 1) as i64))
                    }
                }
                Expectation::ObjectColon => {
                    if byte == b':' {
                        self.index += 1;
                        work += 1;
                        if let Some(Frame::Object { state, .. }) = self.frames.last_mut() {
                            *state = ObjectState::Value;
                        }
                        Ok(())
                    } else {
                        Err(jiffy_error::invalid_json((self.index + 1) as i64))
                    }
                }
                Expectation::ObjectComma => match byte {
                    b',' => {
                        self.index += 1;
                        work += 1;
                        if let Some(Frame::Object { state, .. }) = self.frames.last_mut() {
                            *state = ObjectState::NextKey;
                        }
                        Ok(())
                    }
                    b'}' => {
                        self.index += 1;
                        work += 1;
                        self.close_object(opts)
                    }
                    _ => Err(jiffy_error::invalid_json((self.index + 1) as i64)),
                },
                Expectation::Done => {
                    if opts.return_trailer {
                        let value = self.top_value.take().expect("done state has a value");
                        self.active = Some(Active::Trailer {
                            value,
                            bytes: Vec::with_capacity(input.len() - self.index),
                        });
                        Ok(())
                    } else {
                        Err(jiffy_error::invalid_trailing_data((self.index + 1) as i64))
                    }
                }
            };
            if let Err(exception) = outcome {
                return (Progress::Complete(Err(exception)), work);
            }
        }
    }

    fn expectation(&self) -> Expectation {
        match self.frames.last() {
            Some(Frame::Array { state, .. }) => match state {
                ArrayState::FirstValue => Expectation::ArrayValue { may_close: true },
                ArrayState::NextValue => Expectation::ArrayValue { may_close: false },
                ArrayState::CommaOrEnd => Expectation::ArrayComma,
            },
            Some(Frame::Object { state, .. }) => match state {
                ObjectState::FirstKey => Expectation::ObjectKey { may_close: true },
                ObjectState::NextKey => Expectation::ObjectKey { may_close: false },
                ObjectState::Colon => Expectation::ObjectColon,
                ObjectState::Value => Expectation::ObjectValue,
                ObjectState::CommaOrEnd => Expectation::ObjectComma,
            },
            None if self.top_value.is_some() => Expectation::Done,
            None => Expectation::Value,
        }
    }

    fn start_value(&mut self, byte: u8, input: &[u8], work: &mut usize) -> Result<(), Exception> {
        match byte {
            b'n' => self.start_literal(b"null", LiteralValue::Null, work),
            b't' => self.start_literal(b"true", LiteralValue::True, work),
            b'f' => self.start_literal(b"false", LiteralValue::False, work),
            b'"' => {
                self.index += 1;
                *work += 1;
                self.active = Some(Active::String(StringToken {
                    role: StringRole::Value,
                    bytes: Vec::new(),
                    state: StringState::Normal,
                }));
                Ok(())
            }
            b'-' => {
                self.index += 1;
                *work += 1;
                self.active = Some(Active::Number(NumberToken {
                    bytes: vec![b'-'],
                    phase: NumberPhase::Sign,
                }));
                Ok(())
            }
            b'0' => {
                let start = self.index;
                self.index += 1;
                *work += 1;
                self.active = Some(Active::Number(NumberToken {
                    bytes: vec![b'0'],
                    phase: NumberPhase::Zero { at: start },
                }));
                Ok(())
            }
            b'1'..=b'9' => {
                self.index += 1;
                *work += 1;
                self.active = Some(Active::Number(NumberToken {
                    bytes: vec![byte],
                    phase: NumberPhase::Integer,
                }));
                Ok(())
            }
            b'[' => {
                self.index += 1;
                *work += 1;
                self.frames.push(Frame::Array {
                    items: Vec::new(),
                    state: ArrayState::FirstValue,
                });
                Ok(())
            }
            b'{' => {
                self.index += 1;
                *work += 1;
                self.frames.push(Frame::Object {
                    pairs: Vec::new(),
                    key: None,
                    state: ObjectState::FirstKey,
                });
                Ok(())
            }
            _ => {
                let _ = input;
                Err(jiffy_error::invalid_json((self.index + 1) as i64))
            }
        }
    }

    fn start_literal(
        &mut self,
        expected: &'static [u8],
        value: LiteralValue,
        work: &mut usize,
    ) -> Result<(), Exception> {
        let start = self.index;
        self.index += 1;
        *work += 1;
        self.active = Some(Active::Literal(LiteralToken {
            start,
            expected,
            next: 1,
            value,
        }));
        Ok(())
    }

    fn step_active(
        &mut self,
        active: Active,
        input: &[u8],
        opts: &DecodeOptions,
        limit: usize,
        work: &mut usize,
    ) -> Result<Option<Result<Term, Exception>>, Exception> {
        match active {
            Active::String(mut token) => {
                let mut complete = false;
                while *work < limit {
                    if self.step_string(&mut token, input, work)? {
                        complete = true;
                        break;
                    }
                }
                if complete {
                    let term = Term::binary(token.bytes);
                    match token.role {
                        StringRole::Value => self.accept_value(term),
                        StringRole::Key => self.accept_key(term),
                    }
                } else {
                    self.active = Some(Active::String(token));
                }
            }
            Active::Number(mut token) => {
                let mut complete = false;
                while *work < limit {
                    if self.step_number(&mut token, input, work)? {
                        complete = true;
                        break;
                    }
                }
                if complete {
                    let source = std::str::from_utf8(&token.bytes)
                        .expect("number scanner only stores ASCII");
                    self.accept_value(number_token_to_term(source)?);
                } else {
                    self.active = Some(Active::Number(token));
                }
            }
            Active::Literal(mut token) => {
                let mut complete = false;
                while *work < limit {
                    if self.step_literal(&mut token, input, work)? {
                        complete = true;
                        break;
                    }
                }
                if complete {
                    let value = match token.value {
                        LiteralValue::Null => opts.null_term.clone(),
                        LiteralValue::True => atom("true"),
                        LiteralValue::False => atom("false"),
                    };
                    self.accept_value(value);
                } else {
                    self.active = Some(Active::Literal(token));
                }
            }
            Active::BuildArray {
                mut items,
                mut tail,
            } => {
                // Keep an empty builder active when its final member consumes
                // the slice's last work unit. The former one-member-per-step
                // path also yielded before the following zero-work completion
                // pass, so accepting only when we enter with budget preserves
                // both the yield boundary and reduction charging.
                while *work < limit {
                    let Some(item) = items.pop() else {
                        self.accept_value(tail);
                        return Ok(None);
                    };
                    tail = Term::cons(item, tail);
                    *work += 1;
                }
                self.active = Some(Active::BuildArray { items, tail });
            }
            Active::BuildObject {
                mut pairs,
                mut tail,
                mut seen,
            } => {
                // As with arrays, finishing the last member exactly at the
                // limit must leave the empty builder for the next slice.
                while *work < limit {
                    let Some((key, value)) = pairs.pop() else {
                        self.accept_value(Term::tuple1(tail));
                        return Ok(None);
                    };
                    let keep = match &mut seen {
                        Some(seen) => {
                            let bytes = match key.view() {
                                ReprView::Binary(bytes) => bytes,
                                _ => unreachable!("JSON object keys are binaries"),
                            };
                            let prior_len = seen.len();
                            seen.get_or_insert_with(bytes, <[u8]>::to_vec);
                            seen.len() != prior_len
                        }
                        None => true,
                    };
                    if keep {
                        tail = Term::cons(Term::tuple2(key, value), tail);
                    }
                    *work += 1;
                }
                self.active = Some(Active::BuildObject { pairs, tail, seen });
            }
            Active::BuildMap { pairs } => {
                *work = work.saturating_add(pairs.len().max(1));
                self.accept_value(Term::map_from_pairs(pairs));
            }
            Active::Trailer { value, mut bytes } => {
                let remaining = input.len() - self.index;
                let allowance = remaining.min(limit.saturating_sub(*work).max(1));
                bytes.extend_from_slice(&input[self.index..self.index + allowance]);
                self.index += allowance;
                *work += allowance;
                if self.index == input.len() {
                    return Ok(Some(Ok(Term::tuple(vec![
                        atom("has_trailer"),
                        value,
                        Term::binary(bytes),
                    ]))));
                }
                self.active = Some(Active::Trailer { value, bytes });
            }
        }
        Ok(None)
    }

    /// Process at most one input byte from a string token. Returns true after
    /// consuming its closing quote.
    fn step_string(
        &mut self,
        token: &mut StringToken,
        input: &[u8],
        work: &mut usize,
    ) -> Result<bool, Exception> {
        if self.index >= input.len() {
            let at = match token.state {
                StringState::Normal => self.index,
                StringState::Escape { slash } => slash,
                StringState::Unicode { first_hex, .. }
                | StringState::LowUnicode { first_hex, .. } => first_hex,
                StringState::LowSlash { at, .. } | StringState::LowU { at, .. } => at,
                StringState::Utf8 { start, .. } => start,
            };
            return Err(jiffy_error::invalid_string_decode((at + 1) as i64));
        }

        let byte = input[self.index];
        match &mut token.state {
            StringState::Normal => match byte {
                b'"' => {
                    self.index += 1;
                    *work += 1;
                    return Ok(true);
                }
                b'\\' => {
                    let slash = self.index;
                    self.index += 1;
                    *work += 1;
                    token.state = StringState::Escape { slash };
                }
                0x00..=0x1f => {
                    return Err(jiffy_error::invalid_string_decode((self.index + 1) as i64));
                }
                0x20..=0x7f => {
                    token.bytes.push(byte);
                    self.index += 1;
                    *work += 1;
                }
                _ => {
                    let (remaining, first_min, first_max) =
                        utf8_sequence(byte).ok_or_else(|| {
                            jiffy_error::invalid_string_decode((self.index + 1) as i64)
                        })?;
                    let start = self.index;
                    token.bytes.push(byte);
                    self.index += 1;
                    *work += 1;
                    token.state = StringState::Utf8 {
                        start,
                        remaining,
                        first_min,
                        first_max,
                        first: true,
                    };
                }
            },
            StringState::Escape { slash } => {
                let slash = *slash;
                self.index += 1;
                *work += 1;
                match byte {
                    b'"' | b'\\' | b'/' => {
                        token.bytes.push(byte);
                        token.state = StringState::Normal;
                    }
                    b'b' => {
                        token.bytes.push(0x08);
                        token.state = StringState::Normal;
                    }
                    b'f' => {
                        token.bytes.push(0x0c);
                        token.state = StringState::Normal;
                    }
                    b'n' => {
                        token.bytes.push(b'\n');
                        token.state = StringState::Normal;
                    }
                    b'r' => {
                        token.bytes.push(b'\r');
                        token.state = StringState::Normal;
                    }
                    b't' => {
                        token.bytes.push(b'\t');
                        token.state = StringState::Normal;
                    }
                    b'u' => {
                        token.state = StringState::Unicode {
                            first_hex: self.index,
                            digits: 0,
                            value: 0,
                        };
                    }
                    _ => return Err(jiffy_error::invalid_string_decode((slash + 2) as i64)),
                }
            }
            StringState::Unicode {
                first_hex,
                digits,
                value,
            } => {
                let Some(digit) = hex_digit(byte) else {
                    return Err(jiffy_error::invalid_string_decode((*first_hex + 1) as i64));
                };
                *value = (*value << 4) | digit;
                *digits += 1;
                self.index += 1;
                *work += 1;
                if *digits == 4 {
                    let unit = *value;
                    if (0xd800..0xdc00).contains(&unit) {
                        let at = self.index;
                        if at + 6 >= input.len() {
                            return Err(jiffy_error::invalid_string_decode((at + 1) as i64));
                        }
                        token.state = StringState::LowSlash { high: unit, at };
                    } else if (0xdc00..=0xdfff).contains(&unit) {
                        return Err(jiffy_error::invalid_string_decode((self.index + 1) as i64));
                    } else {
                        push_codepoint(&mut token.bytes, unit, *first_hex)?;
                        token.state = StringState::Normal;
                    }
                }
            }
            StringState::LowSlash { high, at } => {
                let high = *high;
                let at = *at;
                if byte != b'\\' {
                    return Err(jiffy_error::invalid_string_decode((at + 2) as i64));
                }
                self.index += 1;
                *work += 1;
                token.state = StringState::LowU { high, at };
            }
            StringState::LowU { high, at } => {
                let high = *high;
                let at = *at;
                if byte != b'u' {
                    return Err(jiffy_error::invalid_string_decode((at + 3) as i64));
                }
                self.index += 1;
                *work += 1;
                token.state = StringState::LowUnicode {
                    high,
                    first_hex: self.index,
                    digits: 0,
                    value: 0,
                };
            }
            StringState::LowUnicode {
                high,
                first_hex,
                digits,
                value,
            } => {
                let Some(digit) = hex_digit(byte) else {
                    return Err(jiffy_error::invalid_string_decode((*first_hex + 1) as i64));
                };
                *value = (*value << 4) | digit;
                *digits += 1;
                self.index += 1;
                *work += 1;
                if *digits == 4 {
                    if !(0xdc00..=0xdfff).contains(value) {
                        return Err(jiffy_error::invalid_string_decode((*first_hex + 1) as i64));
                    }
                    let scalar = 0x1_0000 + ((*high - 0xd800) << 10) + (*value - 0xdc00);
                    push_codepoint(&mut token.bytes, scalar, *first_hex)?;
                    token.state = StringState::Normal;
                }
            }
            StringState::Utf8 {
                start,
                remaining,
                first_min,
                first_max,
                first,
            } => {
                let valid = if *first {
                    (*first_min..=*first_max).contains(&byte)
                } else {
                    (0x80..=0xbf).contains(&byte)
                };
                if !valid {
                    return Err(jiffy_error::invalid_string_decode((*start + 1) as i64));
                }
                token.bytes.push(byte);
                self.index += 1;
                *work += 1;
                *remaining -= 1;
                *first = false;
                if *remaining == 0 {
                    token.state = StringState::Normal;
                }
            }
        }
        Ok(false)
    }

    fn step_literal(
        &mut self,
        token: &mut LiteralToken,
        input: &[u8],
        work: &mut usize,
    ) -> Result<bool, Exception> {
        if token.next == token.expected.len() {
            return Ok(true);
        }
        if self.index >= input.len() || input[self.index] != token.expected[token.next] {
            return Err(jiffy_error::invalid_literal((token.start + 1) as i64));
        }
        self.index += 1;
        *work += 1;
        token.next += 1;
        Ok(token.next == token.expected.len())
    }

    fn step_number(
        &mut self,
        token: &mut NumberToken,
        input: &[u8],
        work: &mut usize,
    ) -> Result<bool, Exception> {
        let Some(&byte) = input.get(self.index) else {
            return match token.phase {
                NumberPhase::Sign
                | NumberPhase::Dot
                | NumberPhase::Exponent
                | NumberPhase::ExponentSign => {
                    Err(jiffy_error::invalid_number((self.index + 1) as i64))
                }
                _ => Ok(true),
            };
        };

        let phase = token.phase;
        let index = self.index;
        let mut consume = |phase| {
            token.bytes.push(byte);
            token.phase = phase;
            self.index += 1;
            *work += 1;
        };
        match phase {
            NumberPhase::Sign => match byte {
                b'0' => consume(NumberPhase::Zero { at: index }),
                b'1'..=b'9' => consume(NumberPhase::Integer),
                _ => return Err(jiffy_error::invalid_number((self.index + 1) as i64)),
            },
            NumberPhase::Zero { at } => match byte {
                b'0'..=b'9' => {
                    return Err(jiffy_error::invalid_number((at + 1) as i64));
                }
                b'.' => consume(NumberPhase::Dot),
                b'e' | b'E' => consume(NumberPhase::Exponent),
                _ => return Ok(true),
            },
            NumberPhase::Integer => match byte {
                b'0'..=b'9' => consume(NumberPhase::Integer),
                b'.' => consume(NumberPhase::Dot),
                b'e' | b'E' => consume(NumberPhase::Exponent),
                _ => return Ok(true),
            },
            NumberPhase::Dot => match byte {
                b'0'..=b'9' => consume(NumberPhase::Fraction),
                _ => return Err(jiffy_error::invalid_number((self.index + 1) as i64)),
            },
            NumberPhase::Fraction => match byte {
                b'0'..=b'9' => consume(NumberPhase::Fraction),
                b'e' | b'E' => consume(NumberPhase::Exponent),
                _ => return Ok(true),
            },
            NumberPhase::Exponent => match byte {
                b'+' | b'-' => consume(NumberPhase::ExponentSign),
                b'0'..=b'9' => consume(NumberPhase::ExponentDigits),
                _ => return Err(jiffy_error::invalid_number((self.index + 1) as i64)),
            },
            NumberPhase::ExponentSign => match byte {
                b'0'..=b'9' => consume(NumberPhase::ExponentDigits),
                _ => return Err(jiffy_error::invalid_number((self.index + 1) as i64)),
            },
            NumberPhase::ExponentDigits => match byte {
                b'0'..=b'9' => consume(NumberPhase::ExponentDigits),
                _ => return Ok(true),
            },
        }
        Ok(false)
    }

    fn accept_key(&mut self, key: Term) {
        let Some(Frame::Object {
            key: slot, state, ..
        }) = self.frames.last_mut()
        else {
            unreachable!("a key token only starts inside an object")
        };
        *slot = Some(key);
        *state = ObjectState::Colon;
    }

    fn accept_value(&mut self, value: Term) {
        match self.frames.last_mut() {
            Some(Frame::Array { items, state }) => {
                items.push(value);
                *state = ArrayState::CommaOrEnd;
            }
            Some(Frame::Object {
                pairs, key, state, ..
            }) => {
                let key = key.take().expect("object value follows a parsed key");
                pairs.push((key, value));
                *state = ObjectState::CommaOrEnd;
            }
            None => self.top_value = Some(value),
        }
    }

    fn close_array(&mut self) -> Result<(), Exception> {
        let Some(Frame::Array { items, .. }) = self.frames.pop() else {
            return Err(jiffy_error::invalid_json((self.index + 1) as i64));
        };
        self.active = Some(Active::BuildArray {
            items,
            tail: Term::nil(),
        });
        Ok(())
    }

    fn close_object(&mut self, opts: &DecodeOptions) -> Result<(), Exception> {
        let Some(Frame::Object { pairs, .. }) = self.frames.pop() else {
            return Err(jiffy_error::invalid_json((self.index + 1) as i64));
        };
        self.active = Some(if opts.return_maps {
            Active::BuildMap { pairs }
        } else {
            Active::BuildObject {
                pairs,
                tail: Term::nil(),
                seen: opts
                    .dedupe_keys
                    .then(|| HashSet::with_hasher(RandomState::new())),
            }
        });
        Ok(())
    }

    fn finish_at_eof(&mut self) -> Result<Term, Exception> {
        if self.active.is_some() {
            unreachable!("active tokens handle their own EOF")
        }
        if self.frames.is_empty()
            && let Some(value) = self.top_value.take()
        {
            return Ok(value);
        }
        Err(jiffy_error::truncated_json((self.index + 1) as i64))
    }

    fn root_count(&self) -> usize {
        let frame_roots = self
            .frames
            .iter()
            .map(|frame| match frame {
                Frame::Array { items, .. } => items.len(),
                Frame::Object { pairs, key, .. } => pairs.len() * 2 + usize::from(key.is_some()),
            })
            .sum::<usize>();
        frame_roots
            + usize::from(self.top_value.is_some())
            + self.active.as_ref().map_or(0, Active::root_count)
    }

    fn roots_mut<'a>(&'a mut self, roots: &mut Vec<&'a mut Term>) {
        for frame in &mut self.frames {
            match frame {
                Frame::Array { items, .. } => roots.extend(items.iter_mut()),
                Frame::Object { pairs, key, .. } => {
                    for (key, value) in pairs {
                        roots.push(key);
                        roots.push(value);
                    }
                    if let Some(key) = key {
                        roots.push(key);
                    }
                }
            }
        }
        if let Some(value) = &mut self.top_value {
            roots.push(value);
        }
        if let Some(active) = &mut self.active {
            active.roots_mut(roots);
        }
    }
}

impl Active {
    fn root_count(&self) -> usize {
        match self {
            Self::String(_) | Self::Number(_) | Self::Literal(_) => 0,
            Self::BuildArray { items, .. } => items.len() + 1,
            Self::BuildObject { pairs, .. } => pairs.len() * 2 + 1,
            Self::BuildMap { pairs } => pairs.len() * 2,
            Self::Trailer { .. } => 1,
        }
    }

    fn roots_mut<'a>(&'a mut self, roots: &mut Vec<&'a mut Term>) {
        match self {
            Self::String(_) | Self::Number(_) | Self::Literal(_) => {}
            Self::BuildArray { items, tail } => {
                roots.extend(items.iter_mut());
                roots.push(tail);
            }
            Self::BuildObject { pairs, tail, .. } => {
                for (key, value) in pairs {
                    roots.push(key);
                    roots.push(value);
                }
                roots.push(tail);
            }
            Self::BuildMap { pairs } => {
                for (key, value) in pairs {
                    roots.push(key);
                    roots.push(value);
                }
            }
            Self::Trailer { value, .. } => roots.push(value),
        }
    }
}

fn number_token_to_term(source: &str) -> Result<Term, Exception> {
    if let Ok(integer) = source.parse::<i64>() {
        return Ok(Term::from(integer));
    }
    if source.contains('.') || source.contains('e') || source.contains('E') {
        return match source.parse::<f64>() {
            Ok(float) if float.is_finite() => Ok(Term::from(float)),
            _ => Err(jiffy_error::range(source.as_bytes().to_vec())),
        };
    }
    NumBigInt::from_str(source)
        .map(Term::bigint)
        .map_err(|_| jiffy_error::invalid_json(0))
}

fn push_codepoint(out: &mut Vec<u8>, scalar: u32, error_at: usize) -> Result<(), Exception> {
    let character = char::from_u32(scalar)
        .ok_or_else(|| jiffy_error::invalid_string_decode((error_at + 1) as i64))?;
    let mut buffer = [0u8; 4];
    out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    Ok(())
}

fn utf8_sequence(byte: u8) -> Option<(u8, u8, u8)> {
    match byte {
        0xc2..=0xdf => Some((1, 0x80, 0xbf)),
        0xe0 => Some((2, 0xa0, 0xbf)),
        0xe1..=0xec | 0xee..=0xef => Some((2, 0x80, 0xbf)),
        0xed => Some((2, 0x80, 0x9f)),
        0xf0 => Some((3, 0x90, 0xbf)),
        0xf1..=0xf3 => Some((3, 0x80, 0xbf)),
        0xf4 => Some((3, 0x80, 0x8f)),
        _ => None,
    }
}

fn hex_digit(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t')
}

fn atom(name: &str) -> Term {
    let atom: erly_symbols::Atom = name.parse().expect("static atom name is valid");
    Term::atom(atom)
}
