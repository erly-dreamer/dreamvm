//! Resumable JSON decoder state machine.
//!
//! This is a port of the state machine in jiffy 2.0.1 `c_src/decoder.c`, so
//! accepted documents, error kinds, and error positions match the NIF. The
//! parser owns no terms and recurses nowhere: container nesting lives in a
//! heap stack, so document depth is bounded only by memory, and a caller may
//! stop between any two [`Parser::step`] calls to yield its scheduler slice.
//!
//! The parser reports a document as a flat stream of [`Event`]s. A container
//! is closed by one event that carries its element count; a caller that keeps
//! a stack of finished values can fold each close without a document tree.

use std::collections::HashSet;

/// Byte slice stored inside a decoder's contiguous arena buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StringSlice {
    pub(crate) start: u32,
    pub(crate) len: u32,
}

impl StringSlice {
    #[inline]
    pub(crate) fn as_bytes(self, arena: &[u8]) -> &[u8] {
        let start = self.start as usize;
        &arena[start..start + self.len as usize]
    }
}

/// Arena-backed scalar produced by [`Parser::step_arena`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ArenaScalar {
    Null,
    True,
    False,
    String(StringSlice),
    Int(i64),
    BigInt(StringSlice),
    Float(f64),
    OutOfRange(StringSlice),
}

/// Arena-backed event produced by [`Parser::step_arena`].
#[derive(Debug, PartialEq)]
pub(crate) enum ArenaEvent {
    Scalar(ArenaScalar),
    Key(StringSlice),
    CloseArray {
        len: usize,
    },
    CloseObject {
        pairs: usize,
        keep: Option<Vec<bool>>,
    },
}

/// Arena-backed parser step.
#[derive(Debug, PartialEq)]
pub(crate) enum ArenaStep {
    Event(ArenaEvent),
    Finished,
}

/// One JSON value that is not a container.
#[derive(Debug, PartialEq)]
pub(crate) enum Scalar {
    Null,
    True,
    False,
    /// Unescaped, UTF-8 validated string body.
    String(Vec<u8>),
    /// Integer that fits a signed 64-bit machine word.
    Int(i64),
    /// Decimal text, sign included, of an integer beyond 64 bits.
    BigInt(Vec<u8>),
    Float(f64),
    /// Number text whose value is not a finite double (jiffy `bigdbl`).
    OutOfRange(Vec<u8>),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Event {
    Scalar(Scalar),
    /// An object member name; its value is the next completed value.
    Key(Vec<u8>),
    CloseArray {
        len: usize,
    },
    CloseObject {
        pairs: usize,
        /// With `dedupe_keys`, which of the pairs survive (the last
        /// occurrence of every key); `None` when no key repeats.
        keep: Option<Vec<bool>>,
    },
}

#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    /// Malformed document; `position` is jiffy's 1-based byte position.
    Syntax {
        position: usize,
        kind: &'static str,
    },
    Allocation,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Event(Event),
    /// The caller's byte budget is spent; call again to continue.
    Yield,
    /// No more input is consumed; call [`Parser::finish`].
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Value,
    Object,
    Array,
    Key,
    Colon,
    Comma,
    Done,
}

pub(crate) struct Parser {
    stack: Vec<State>,
    /// Elements collected so far by each open container (keys count).
    counts: Vec<usize>,
    /// With `dedupe_keys`, the member names of each open container.
    names: Option<Vec<Vec<Vec<u8>>>>,
    /// Arena-backed member names for `step_arena` when `dedupe_keys` is set.
    arena_names: Option<Vec<Vec<StringSlice>>>,
    pos: usize,
}

fn syntax(position: usize, kind: &'static str) -> Failure {
    Failure::Syntax {
        position: position + 1,
        kind,
    }
}

fn is_json_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t')
}

fn skip_whitespace(input: &[u8], mut at: usize) -> usize {
    while at < input.len() && is_json_space(input[at]) {
        at += 1;
    }
    at
}

fn hex4(input: &[u8]) -> Option<u32> {
    let digits = input.get(..4)?;
    digits.iter().try_fold(0u32, |acc, byte| {
        char::from(*byte)
            .to_digit(16)
            .map(|digit| (acc << 4) | digit)
    })
}

/// Length of the valid UTF-8 sequence that starts `input`, or 0.
fn utf8_sequence_len(input: &[u8]) -> usize {
    let len = match input.first() {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => return 0,
    };
    match input.get(..len).map(std::str::from_utf8) {
        Some(Ok(_)) => len,
        _ => 0,
    }
}

fn push_all(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Failure> {
    out.try_reserve(bytes.len())
        .map_err(|_| Failure::Allocation)?;
    out.extend_from_slice(bytes);
    Ok(())
}

impl Parser {
    pub(crate) fn new(dedupe_keys: bool) -> Self {
        Self {
            stack: vec![State::Value],
            counts: vec![0],
            names: dedupe_keys.then(|| vec![Vec::new()]),
            arena_names: None,
            pos: 0,
        }
    }

    pub(crate) fn new_arena(dedupe_keys: bool) -> Self {
        Self {
            stack: vec![State::Value],
            counts: vec![0],
            names: None,
            arena_names: dedupe_keys.then(|| vec![Vec::new()]),
            pos: 0,
        }
    }

    /// Bytes consumed so far.
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    fn current(&self) -> Option<State> {
        self.stack.last().copied()
    }

    fn fault(&self, kind: &'static str) -> Failure {
        syntax(self.pos, kind)
    }

    fn push(&mut self, state: State) -> Result<(), Failure> {
        self.stack.try_reserve(1).map_err(|_| Failure::Allocation)?;
        self.stack.push(state);
        Ok(())
    }

    fn open(&mut self, container: State, first: State) -> Result<(), Failure> {
        self.stack.try_reserve(2).map_err(|_| Failure::Allocation)?;
        self.counts
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.stack.push(container);
        self.stack.push(first);
        self.counts.push(0);
        if let Some(names) = &mut self.names {
            names.try_reserve(1).map_err(|_| Failure::Allocation)?;
            names.push(Vec::new());
        }
        if let Some(names) = &mut self.arena_names {
            names.try_reserve(1).map_err(|_| Failure::Allocation)?;
            names.push(Vec::new());
        }
        Ok(())
    }

    /// Bookkeeping after a value completed: it either finishes the document
    /// or becomes the next element of the enclosing container.
    fn value_completed(&mut self) -> Result<(), Failure> {
        match self.current() {
            None => self.push(State::Done)?,
            Some(State::Value | State::Key) => {}
            Some(_) => {
                self.push(State::Comma)?;
                if let Some(count) = self.counts.last_mut() {
                    *count += 1;
                }
            }
        }
        Ok(())
    }

    fn pop_expecting(&mut self, state: State) -> bool {
        self.stack.pop() == Some(state)
    }

    fn close_container(&mut self) -> usize {
        if let Some(names) = &mut self.names {
            names.pop();
        }
        if let Some(names) = &mut self.arena_names {
            names.pop();
        }
        self.counts.pop().unwrap_or(0)
    }

    /// Advance to the next event using `arena` for string and big-number storage.
    pub(crate) fn step_arena(
        &mut self,
        input: &[u8],
        arena: &mut Vec<u8>,
    ) -> Result<ArenaStep, Failure> {
        let len = input.len();
        while self.pos < len {
            let byte = input[self.pos];
            let Some(state) = self.current() else {
                return Err(self.fault("invalid_internal_state"));
            };
            match state {
                State::Value => {
                    if let Some(event) = self.value_arena(input, byte, arena)? {
                        return Ok(ArenaStep::Event(event));
                    }
                }
                State::Key => {
                    if let Some(event) = self.key_arena(input, byte, arena)? {
                        return Ok(ArenaStep::Event(event));
                    }
                }
                State::Colon => match byte {
                    b if is_json_space(b) => self.pos = skip_whitespace(input, self.pos + 1),
                    b':' => {
                        self.stack.pop();
                        self.push(State::Value)?;
                        self.pos += 1;
                    }
                    _ => return Err(self.fault("invalid_json")),
                },
                State::Comma => {
                    if let Some(event) = self.comma_arena(input, arena, byte)? {
                        return Ok(ArenaStep::Event(event));
                    }
                }
                State::Done => {
                    if is_json_space(byte) {
                        self.pos = skip_whitespace(input, self.pos + 1);
                    } else {
                        return Ok(ArenaStep::Finished);
                    }
                }
                State::Object | State::Array => {
                    return Err(self.fault("invalid_internal_state"));
                }
            }
        }
        Ok(ArenaStep::Finished)
    }

    fn string_slice_into(
        &mut self,
        input: &[u8],
        arena: &mut Vec<u8>,
    ) -> Result<StringSlice, Option<Failure>> {
        let start = arena.len();
        self.string_into(input, arena)?;
        let len = arena.len() - start;
        let start = u32::try_from(start).map_err(|_| Some(Failure::Allocation))?;
        let len = u32::try_from(len).map_err(|_| Some(Failure::Allocation))?;
        Ok(StringSlice { start, len })
    }

    fn value_arena(
        &mut self,
        input: &[u8],
        byte: u8,
        arena: &mut Vec<u8>,
    ) -> Result<Option<ArenaEvent>, Failure> {
        let scalar = match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                return Ok(None);
            }
            b'n' => self.literal_arena(input, b"null", ArenaScalar::Null, 3)?,
            b't' => self.literal_arena(input, b"true", ArenaScalar::True, 3)?,
            b'f' => self.literal_arena(input, b"false", ArenaScalar::False, 4)?,
            b'"' => match self.string_slice_into(input, arena) {
                Ok(slice) => {
                    self.stack.pop();
                    ArenaScalar::String(slice)
                }
                Err(None) => return Err(self.fault("invalid_string")),
                Err(Some(failure)) => return Err(failure),
            },
            b'-' | b'0'..=b'9' => {
                let scalar = self.number_arena(input, arena)?;
                self.stack.pop();
                scalar
            }
            b'{' => {
                self.open(State::Object, State::Key)?;
                self.pos += 1;
                return Ok(None);
            }
            b'[' => {
                self.open(State::Array, State::Value)?;
                self.pos += 1;
                return Ok(None);
            }
            b']' => {
                if self.counts.last().copied().unwrap_or(0) != 0 {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                if !self.pop_expecting(State::Array) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let len = self.close_container();
                self.pos += 1;
                self.value_completed()?;
                return Ok(Some(ArenaEvent::CloseArray { len }));
            }
            _ => return Err(self.fault("invalid_json")),
        };
        self.value_completed()?;
        Ok(Some(ArenaEvent::Scalar(scalar)))
    }

    fn literal_arena(
        &mut self,
        input: &[u8],
        word: &'static [u8],
        scalar: ArenaScalar,
        lookahead: usize,
    ) -> Result<ArenaScalar, Failure> {
        if self.pos + lookahead >= input.len() || &input[self.pos..self.pos + word.len()] != word {
            return Err(self.fault("invalid_literal"));
        }
        self.stack.pop();
        self.pos += word.len();
        Ok(scalar)
    }

    fn key_arena(
        &mut self,
        input: &[u8],
        byte: u8,
        arena: &mut Vec<u8>,
    ) -> Result<Option<ArenaEvent>, Failure> {
        match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                Ok(None)
            }
            b'"' => {
                let slice = match self.string_slice_into(input, arena) {
                    Ok(slice) => slice,
                    Err(None) => return Err(self.fault("invalid_string")),
                    Err(Some(failure)) => return Err(failure),
                };
                if let Some(frame) = self.arena_names.as_mut().and_then(|names| names.last_mut()) {
                    frame.try_reserve(1).map_err(|_| Failure::Allocation)?;
                    frame.push(slice);
                }
                self.stack.pop();
                self.push(State::Colon)?;
                if let Some(count) = self.counts.last_mut() {
                    *count += 1;
                }
                Ok(Some(ArenaEvent::Key(slice)))
            }
            b'}' => {
                if self.counts.last().copied().unwrap_or(0) != 0 {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                self.stack.pop();
                self.stack.pop();
                self.close_container();
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(ArenaEvent::CloseObject {
                    pairs: 0,
                    keep: None,
                }))
            }
            _ => Err(self.fault("invalid_json")),
        }
    }

    fn comma_arena(
        &mut self,
        input: &[u8],
        arena: &[u8],
        byte: u8,
    ) -> Result<Option<ArenaEvent>, Failure> {
        match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                Ok(None)
            }
            b',' => {
                self.stack.pop();
                match self.current() {
                    Some(State::Object) => self.push(State::Key)?,
                    Some(State::Array) => self.push(State::Value)?,
                    _ => return Err(self.fault("internal_error")),
                }
                self.pos += 1;
                Ok(None)
            }
            b'}' => {
                self.stack.pop();
                if !self.pop_expecting(State::Object) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let names = self.arena_names.as_mut().and_then(Vec::pop);
                let elements = self.counts.pop().unwrap_or(0);
                let pairs = elements / 2;
                let keep = names.map(|names| keep_last_occurrences_arena(&names, arena));
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(ArenaEvent::CloseObject {
                    pairs,
                    keep: keep.flatten(),
                }))
            }
            b']' => {
                self.stack.pop();
                if !self.pop_expecting(State::Array) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let len = self.close_container();
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(ArenaEvent::CloseArray { len }))
            }
            _ => Err(self.fault("invalid_json")),
        }
    }

    fn number_arena(&mut self, input: &[u8], arena: &mut Vec<u8>) -> Result<ArenaScalar, Failure> {
        let (text, parsed) = self.scan_number(input)?;
        match parsed {
            ParsedNumber::Int(value) => Ok(ArenaScalar::Int(value)),
            ParsedNumber::BigInt => Ok(ArenaScalar::BigInt(push_slice(arena, text)?)),
            ParsedNumber::Float(value) => Ok(ArenaScalar::Float(value)),
            ParsedNumber::OutOfRange => Ok(ArenaScalar::OutOfRange(push_slice(arena, text)?)),
        }
    }

    /// Advance to the next event, or stop at `yield_at` / end of input.
    pub(crate) fn step(&mut self, input: &[u8], yield_at: usize) -> Result<Step, Failure> {
        let len = input.len();
        while self.pos < len {
            if self.pos >= yield_at {
                return Ok(Step::Yield);
            }
            let byte = input[self.pos];
            let Some(state) = self.current() else {
                return Err(self.fault("invalid_internal_state"));
            };
            match state {
                State::Value => {
                    if let Some(event) = self.value(input, byte)? {
                        return Ok(Step::Event(event));
                    }
                }
                State::Key => {
                    if let Some(event) = self.key(input, byte)? {
                        return Ok(Step::Event(event));
                    }
                }
                State::Colon => match byte {
                    b if is_json_space(b) => self.pos = skip_whitespace(input, self.pos + 1),
                    b':' => {
                        self.stack.pop();
                        self.push(State::Value)?;
                        self.pos += 1;
                    }
                    _ => return Err(self.fault("invalid_json")),
                },
                State::Comma => {
                    if let Some(event) = self.comma(input, byte)? {
                        return Ok(Step::Event(event));
                    }
                }
                State::Done => {
                    if is_json_space(byte) {
                        self.pos = skip_whitespace(input, self.pos + 1);
                    } else {
                        return Ok(Step::Finished);
                    }
                }
                State::Object | State::Array => {
                    return Err(self.fault("invalid_internal_state"));
                }
            }
        }
        Ok(Step::Finished)
    }

    fn value(&mut self, input: &[u8], byte: u8) -> Result<Option<Event>, Failure> {
        let scalar = match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                return Ok(None);
            }
            b'n' => self.literal(input, b"null", Scalar::Null, 3)?,
            b't' => self.literal(input, b"true", Scalar::True, 3)?,
            b'f' => self.literal(input, b"false", Scalar::False, 4)?,
            b'"' => match self.string(input) {
                Ok(bytes) => {
                    self.stack.pop();
                    Scalar::String(bytes)
                }
                Err(None) => return Err(self.fault("invalid_string")),
                Err(Some(failure)) => return Err(failure),
            },
            b'-' | b'0'..=b'9' => {
                let scalar = self.number(input)?;
                self.stack.pop();
                scalar
            }
            b'{' => {
                self.open(State::Object, State::Key)?;
                self.pos += 1;
                return Ok(None);
            }
            b'[' => {
                self.open(State::Array, State::Value)?;
                self.pos += 1;
                return Ok(None);
            }
            b']' => {
                if self.counts.last().copied().unwrap_or(0) != 0 {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                if !self.pop_expecting(State::Array) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let len = self.close_container();
                self.pos += 1;
                self.value_completed()?;
                return Ok(Some(Event::CloseArray { len }));
            }
            _ => return Err(self.fault("invalid_json")),
        };
        self.value_completed()?;
        Ok(Some(Event::Scalar(scalar)))
    }

    fn literal(
        &mut self,
        input: &[u8],
        word: &'static [u8],
        scalar: Scalar,
        lookahead: usize,
    ) -> Result<Scalar, Failure> {
        if self.pos + lookahead >= input.len() || &input[self.pos..self.pos + word.len()] != word {
            return Err(self.fault("invalid_literal"));
        }
        self.stack.pop();
        self.pos += word.len();
        Ok(scalar)
    }

    fn key(&mut self, input: &[u8], byte: u8) -> Result<Option<Event>, Failure> {
        match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                Ok(None)
            }
            b'"' => {
                let name = match self.string(input) {
                    Ok(name) => name,
                    Err(None) => return Err(self.fault("invalid_string")),
                    Err(Some(failure)) => return Err(failure),
                };
                if let Some(frame) = self.names.as_mut().and_then(|names| names.last_mut()) {
                    let mut copy = Vec::new();
                    push_all(&mut copy, &name)?;
                    frame.try_reserve(1).map_err(|_| Failure::Allocation)?;
                    frame.push(copy);
                }
                self.stack.pop();
                self.push(State::Colon)?;
                if let Some(count) = self.counts.last_mut() {
                    *count += 1;
                }
                Ok(Some(Event::Key(name)))
            }
            b'}' => {
                if self.counts.last().copied().unwrap_or(0) != 0 {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                self.stack.pop();
                self.stack.pop();
                self.close_container();
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(Event::CloseObject {
                    pairs: 0,
                    keep: None,
                }))
            }
            _ => Err(self.fault("invalid_json")),
        }
    }

    fn comma(&mut self, input: &[u8], byte: u8) -> Result<Option<Event>, Failure> {
        match byte {
            b if is_json_space(b) => {
                self.pos = skip_whitespace(input, self.pos + 1);
                Ok(None)
            }
            b',' => {
                self.stack.pop();
                match self.current() {
                    Some(State::Object) => self.push(State::Key)?,
                    Some(State::Array) => self.push(State::Value)?,
                    _ => return Err(self.fault("internal_error")),
                }
                self.pos += 1;
                Ok(None)
            }
            b'}' => {
                self.stack.pop();
                if !self.pop_expecting(State::Object) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let names = self.names.as_mut().and_then(Vec::pop);
                let elements = self.counts.pop().unwrap_or(0);
                let pairs = elements / 2;
                let keep = names.map(|names| keep_last_occurrences(&names));
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(Event::CloseObject {
                    pairs,
                    keep: keep.flatten(),
                }))
            }
            b']' => {
                self.stack.pop();
                if !self.pop_expecting(State::Array) {
                    return Err(self.fault("invalid_json"));
                }
                self.stack.pop();
                let len = self.close_container();
                self.pos += 1;
                self.value_completed()?;
                Ok(Some(Event::CloseArray { len }))
            }
            _ => Err(self.fault("invalid_json")),
        }
    }

    /// Port of `dec_string`. `Err(None)` is an invalid string at `self.pos`.
    fn string(&mut self, input: &[u8]) -> Result<Vec<u8>, Option<Failure>> {
        let mut out = Vec::new();
        self.string_into(input, &mut out)?;
        Ok(out)
    }

    fn string_into(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Option<Failure>> {
        let len = input.len();
        let mut i = self.pos + 1;
        let result = loop {
            if i >= len {
                break Err(None);
            }
            let byte = input[i];
            if byte < 0x20 {
                break Err(None);
            } else if byte == b'"' {
                i += 1;
                break Ok(());
            } else if byte == b'\\' {
                if i + 1 >= len {
                    break Err(None);
                }
                i += 1;
                let escaped: Option<u8> = match input[i] {
                    b'"' | b'\\' | b'/' => Some(input[i]),
                    b'b' => Some(0x08),
                    b'f' => Some(0x0C),
                    b'n' => Some(b'\n'),
                    b'r' => Some(b'\r'),
                    b't' => Some(b'\t'),
                    b'u' => None,
                    _ => break Err(None),
                };
                if let Some(escaped) = escaped {
                    if let Err(failure) = push_all(out, &[escaped]) {
                        break Err(Some(failure));
                    }
                    i += 1;
                    continue;
                }
                i += 1;
                if i + 4 >= len {
                    break Err(None);
                }
                let Some(mut code) = hex4(&input[i..]) else {
                    break Err(None);
                };
                i += 4;
                if (0xD800..0xDC00).contains(&code) {
                    if i + 6 >= len {
                        break Err(None);
                    }
                    let backslash = input[i];
                    i += 1;
                    if backslash != b'\\' {
                        break Err(None);
                    }
                    let u = input[i];
                    i += 1;
                    if u != b'u' {
                        break Err(None);
                    }
                    let Some(low) = hex4(&input[i..]) else {
                        break Err(None);
                    };
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        break Err(None);
                    }
                    code = ((code & 0x3FF) << 10) + (low & 0x3FF) + 0x10000;
                    i += 4;
                }
                let Some(scalar) = char::from_u32(code) else {
                    break Err(None);
                };
                let mut utf8 = [0u8; 4];
                if let Err(failure) = push_all(out, scalar.encode_utf8(&mut utf8).as_bytes()) {
                    break Err(Some(failure));
                }
            } else if byte < 0x80 {
                let mut end = i + 1;
                while end < len
                    && (0x20..0x80).contains(&input[end])
                    && input[end] != b'"'
                    && input[end] != b'\\'
                {
                    end += 1;
                }
                if let Err(failure) = push_all(out, &input[i..end]) {
                    break Err(Some(failure));
                }
                i = end;
            } else {
                let sequence = utf8_sequence_len(&input[i..]);
                if sequence == 0 {
                    break Err(None);
                }
                if let Err(failure) = push_all(out, &input[i..i + sequence]) {
                    break Err(Some(failure));
                }
                i += sequence;
            }
        };
        self.pos = i;
        result
    }

    /// Port of `dec_number` over jiffy's RFC 8259 number grammar.
    fn number(&mut self, input: &[u8]) -> Result<Scalar, Failure> {
        let (text, parsed) = self.scan_number(input)?;
        Ok(match parsed {
            ParsedNumber::Int(value) => Scalar::Int(value),
            ParsedNumber::BigInt => Scalar::BigInt(copy_text(text)?),
            ParsedNumber::Float(value) => Scalar::Float(value),
            ParsedNumber::OutOfRange => Scalar::OutOfRange(copy_text(text)?),
        })
    }

    fn scan_number<'a>(&mut self, input: &'a [u8]) -> Result<(&'a [u8], ParsedNumber), Failure> {
        let start = self.pos;
        let digit_at = |at: usize| input.get(at).is_some_and(u8::is_ascii_digit);
        let mut p = start;
        let negative = input[p] == b'-';
        if negative {
            p += 1;
            if !digit_at(p) {
                self.pos = p;
                return Err(self.fault("invalid_number"));
            }
        }
        let digits = p;
        // Accumulate negatively so the signed minimum stays representable.
        // The grammar scan already proves that every consumed digit is ASCII.
        let mut integer = Some(0_i64);
        while digit_at(p) {
            let digit = i64::from(input[p] - b'0');
            integer = integer.and_then(|value| value.checked_mul(10)?.checked_sub(digit));
            p += 1;
        }
        if input[digits] == b'0' && p - digits > 1 {
            self.pos = digits;
            return Err(self.fault("invalid_number"));
        }
        let mut integral = true;
        if input.get(p) == Some(&b'.') {
            integral = false;
            p += 1;
            let fraction = p;
            while digit_at(p) {
                p += 1;
            }
            if p == fraction {
                self.pos = p;
                return Err(self.fault("invalid_number"));
            }
        }
        if matches!(input.get(p), Some(b'e' | b'E')) {
            integral = false;
            p += 1;
            if matches!(input.get(p), Some(b'-' | b'+')) {
                p += 1;
            }
            if !digit_at(p) {
                self.pos = p;
                return Err(self.fault("invalid_number"));
            }
            while digit_at(p) {
                p += 1;
            }
        }
        self.pos = p;
        let text = &input[start..p];
        if integral {
            let integer = if negative {
                integer
            } else {
                integer.and_then(i64::checked_neg)
            };
            return Ok((
                text,
                match integer {
                    Some(value) => ParsedNumber::Int(value),
                    None => ParsedNumber::BigInt,
                },
            ));
        }
        // The grammar admits only ASCII, so the float text is valid UTF-8.
        let as_str = std::str::from_utf8(text).map_err(|_| self.fault("invalid_number"))?;
        let nearest = as_str.parse::<f64>().unwrap_or(f64::INFINITY);
        let underflow = nearest == 0.0
            && text
                .split(|b| matches!(b, b'e' | b'E'))
                .next()
                .is_some_and(|mantissa| mantissa.iter().any(|b| (b'1'..=b'9').contains(b)));
        if nearest.is_finite() && !underflow {
            return Ok((text, ParsedNumber::Float(nearest)));
        }
        // jiffy's decoder flags a value that overflows or rounds to zero as
        // out of range and its Erlang wrapper converts it with `IVal *
        // math:pow(10, EVal)`; keep that arithmetic, including its rounding.
        Ok((
            text,
            match wrapper_float(as_str) {
                Some(value) => ParsedNumber::Float(value),
                None => ParsedNumber::OutOfRange,
            },
        ))
    }

    /// Resolve the end of the document once [`Step::Finished`] was returned.
    ///
    /// Returns where trailing bytes begin when `return_trailer` accepts them.
    pub(crate) fn finish(
        &mut self,
        input: &[u8],
        return_trailer: bool,
    ) -> Result<Option<usize>, Failure> {
        let trailer = if self.pos < input.len() {
            if !return_trailer {
                return Err(self.fault("invalid_trailing_data"));
            }
            Some(self.pos)
        } else {
            None
        };
        if self.stack.pop() != Some(State::Done) {
            return Err(self.fault("truncated_json"));
        }
        Ok(trailer)
    }
}

/// `jiffy:finish_decode/1` for a number the NIF reported as out of range.
///
/// `None` is the `{range, Text}` error: an overflowing power of ten or product.
fn wrapper_float(text: &str) -> Option<f64> {
    let Some((mantissa, exponent)) = text.split_once(['e', 'E']) else {
        return text.parse::<f64>().ok().filter(|value| value.is_finite());
    };
    let exponent: i64 = exponent.parse().ok()?;
    let scale = 10f64.powf(exponent as f64);
    let product = mantissa.parse::<f64>().ok()? * scale;
    (scale.is_finite() && product.is_finite()).then_some(product)
}

enum ParsedNumber {
    Int(i64),
    BigInt,
    Float(f64),
    OutOfRange,
}

fn push_slice(arena: &mut Vec<u8>, text: &[u8]) -> Result<StringSlice, Failure> {
    let start = arena.len();
    push_all(arena, text)?;
    let start = u32::try_from(start).map_err(|_| Failure::Allocation)?;
    let len = u32::try_from(text.len()).map_err(|_| Failure::Allocation)?;
    Ok(StringSlice { start, len })
}

fn copy_text(text: &[u8]) -> Result<Vec<u8>, Failure> {
    let mut copy = Vec::new();
    push_all(&mut copy, text)?;
    Ok(copy)
}

/// Mark the last occurrence of every name; `None` when all names are unique.
fn keep_last_occurrences(names: &[Vec<u8>]) -> Option<Vec<bool>> {
    let mut seen = HashSet::with_capacity(names.len());
    let mut keep = vec![false; names.len()];
    let mut dropped = false;
    for (index, name) in names.iter().enumerate().rev() {
        if seen.insert(name.as_slice()) {
            keep[index] = true;
        } else {
            dropped = true;
        }
    }
    dropped.then_some(keep)
}

fn keep_last_occurrences_arena(names: &[StringSlice], arena: &[u8]) -> Option<Vec<bool>> {
    let mut seen = HashSet::with_capacity(names.len());
    let mut keep = vec![false; names.len()];
    let mut dropped = false;
    for (index, slice) in names.iter().enumerate().rev() {
        if seen.insert(slice.as_bytes(arena)) {
            keep[index] = true;
        } else {
            dropped = true;
        }
    }
    dropped.then_some(keep)
}

#[cfg(test)]
mod tests;
