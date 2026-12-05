//! Scanner matching OTP's observable `ei_format` behavior
//! (`erl_call -a` term dialect).
//!
//! The scanner walks a byte cursor and builds [`crate::Term`] values
//! matching OTP's `ei` grammar and integer band. The differential oracle
//! compares structurally (decode `ei`'s bytes, compare the `Term`): `ei`
//! encodes an integer list as `LIST_EXT` while `erly-etf` uses the
//! term-equivalent `STRING_EXT`, and both decode to the identical Erlang
//! term.
//!
//! The `~` vararg format path (`pformat`) is rejected: `erl_call`
//! passes no varargs, so a `~` in a term position (leading, or as a
//! collection element) is invalid. A `~` in literal text, for example
//! inside `"..."`, is preserved.

use crate::{BigInt, EtfFloat, Sign, Term};
use erly_symbols::Atom;

use super::error::{ParseError, ParseErrorKind};

/// `MAXATOMLEN - 1` from `lib/erl_interface/include/ei.h`
/// (`#define MAXATOMLEN (255 + 1)`). `patom` / `ei_x_encode_atom_len`
/// clamp the *input* byte length to this before latin1->utf8.
const MAX_ATOM_INPUT_BYTES: usize = 255;

/// `ERL_MAX = (1 << 27) - 1` from
/// `lib/erl_interface/src/misc/eiext.h`. `ei_encode_long` /
/// `_longlong` emit `INTEGER_EXT` only within `ERL_MIN..=ERL_MAX`;
/// outside that band (and outside `0..=255`) it emits `SMALL_BIG_EXT`.
const ERL_MAX: i64 = (1 << 27) - 1;
/// `ERL_MIN = -(1 << 27)`.
const ERL_MIN: i64 = -(1 << 27);

/// A single-term parse result. `term` is the parsed value; `consumed`
/// is how many bytes the scanner walked. Bytes after `consumed` are
/// trailing and ignored by `erl_call` (which never checks the whole
/// argument was consumed).
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    /// The parsed term.
    pub term: Term,
    /// Bytes the scanner consumed from the front of the input.
    pub consumed: usize,
    /// `input.len() - consumed`: trailing bytes the scanner left
    /// unconsumed. `erl_call` ignores these. `trailing` measures the
    /// cursor, not influence: a float's value is read from a longer
    /// numeric prefix (its exponent) while the cursor stops at the
    /// mantissa end, so exponent bytes can be reported as trailing
    /// even though they shaped the value (see `Scanner::pdigit`).
    pub trailing: usize,
}

/// List-walk accumulator. `elements` collects each parsed element term
/// in order; for the eager-`|` improper form the improper tail is the
/// last entry. `emitted_nil` mirrors the C `ei_x_encode_empty_list`
/// call (the `after != '|'` branch at `]`), distinguishing the empty
/// list `[]` from the eager-improper degenerate form.
#[derive(Default)]
struct ListAcc {
    elements: Vec<Term>,
    emitted_nil: bool,
}

/// A partially-built collection, held on the scanner's heap frame stack
/// while its next child term is scanned.
///
/// One variant per C function that recurses into `eiformat`: `plist`,
/// `ptuple`, `pmap`. Each carries exactly the locals that function held
/// across its recursive call.
enum Frame {
    List(ListFrame),
    Tuple(Vec<Term>),
    Map(MapFrame),
}

/// `plist`'s state across its `eiformat` call.
#[derive(Default)]
struct ListFrame {
    acc: ListAcc,
    /// The byte `plist` read as `after` in the iteration that descended.
    /// Only meaningful between [`Scanner::list_advance`] returning
    /// "needs an element" and the matching [`Scanner::list_accept`].
    after: u8,
}

/// `pmap`'s state across its two `eiformat` calls. `pending_key` is
/// `None` while the key is being scanned and `Some` while the value is.
#[derive(Default)]
struct MapFrame {
    pairs: Vec<(Term, Term)>,
    pending_key: Option<Term>,
}

/// What [`Scanner::scan_one`] produced: a finished term, or a collection
/// that still wants children.
enum ScanStep {
    Complete(Term),
    Descend(Frame),
}

/// What a frame did with the child term the loop just handed it.
enum FrameStep {
    Complete(Term),
    Descend,
}

/// The scanner: a byte cursor over the input.
struct Scanner<'a> {
    bytes: &'a [u8],
    /// Cursor position (index into `bytes`). `eiformat`'s `const
    /// char*` reads a terminating NUL at end-of-input; we model that
    /// by returning a synthetic `\0` once the cursor reaches the end.
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    /// The byte at `pos`, or `0` (the C NUL terminator) at/after end.
    #[inline]
    fn cur(&self) -> u8 {
        self.bytes.get(self.pos).copied().unwrap_or(0)
    }

    /// The byte at `pos + 1`, or `0` at/after end.
    #[inline]
    fn peek1(&self) -> u8 {
        self.bytes.get(self.pos + 1).copied().unwrap_or(0)
    }

    /// `c = *(*fmt)++`: read the current byte and advance. The
    /// cursor may advance one past `bytes.len()` exactly as the C
    /// pointer does after consuming the final NUL; further reads keep
    /// returning `0`.
    #[inline]
    fn bump(&mut self) -> u8 {
        let c = self.cur();
        self.pos += 1;
        c
    }

    /// `--(*fmt)`: step the cursor back one byte.
    #[inline]
    fn back(&mut self) {
        self.pos -= 1;
    }

    /// `while (isspace(*p)) ++p` over ASCII whitespace. `isspace` in
    /// the C locale is space, `\t`, `\n`, `\v`, `\f`, `\r`.
    #[inline]
    fn skip_space(&mut self) {
        while is_space(self.cur()) {
            self.pos += 1;
        }
    }
}

/// ASCII `isspace` (C locale): space, tab, newline, vtab, formfeed, CR.
#[inline]
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// ASCII `isdigit`.
#[inline]
fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

/// ASCII `isalnum` (used by `patom`: `isalnum || '_' || '@'`).
#[inline]
fn is_alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

/// ASCII `islower` (the `eiformat` bare-atom start gate).
#[inline]
fn is_lower(c: u8) -> bool {
    c.is_ascii_lowercase()
}

/// Weak-probe helper: after skipping leading ASCII whitespace, is the
/// first byte a legal `eiformat` term starter? Mirrors the `eiformat`
/// dispatch switch. Never allocates, never panics.
pub fn is_term_starter_after_space(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() && is_space(bytes[i]) {
        i += 1;
    }
    let Some(&c) = bytes.get(i) else {
        return false;
    };
    let next = bytes.get(i + 1).copied().unwrap_or(0);
    match c {
        b'[' | b'{' | b'"' | b'\'' => true,
        b'#' => next == b'{',
        b'-' | b'+' => is_digit(next),
        _ => is_digit(c) || is_lower(c),
    }
}

/// Parse a single `ei_format` term from the front of `bytes`.
///
/// Returns the [`Parsed`] result on success (term plus consumed /
/// trailing byte counts). Trailing bytes are not an error.
pub fn parse(bytes: &[u8]) -> Result<Parsed, ParseError> {
    let mut s = Scanner::new(bytes);
    let term = s.scan_term()?;
    let consumed = s.pos.min(bytes.len());
    Ok(Parsed {
        term,
        consumed,
        trailing: bytes.len() - consumed,
    })
}

impl Scanner<'_> {
    /// Scan one term at the cursor, without putting collection children
    /// on the Rust stack.
    ///
    /// `eiformat`, `plist`, `ptuple`, and `pmap` are mutually recursive in
    /// C, so a faithful transcription made nesting depth a function of the
    /// native stack: 40 000 bytes of `{` overflowed it and aborted the
    /// process, which no caller can catch. The control flow is preserved
    /// exactly -- each C function is still here, split at the point where
    /// it called `eiformat` -- but the parent state lives in `frames` on
    /// the heap instead of in a stack frame. Nesting is then bounded by
    /// memory, which is where OTP's own term decoder bounds it
    /// (`erts/emulator/beam/external.c`'s `dec_term` walks a `WSTACK`).
    ///
    /// Same shape as `erly_etf::decode`'s `read_requested_term` and
    /// `Term`'s `drain_term`: an outer loop that scans one term, and an
    /// inner loop that hands finished terms to parent frames until one
    /// asks for another child.
    fn scan_term(&mut self) -> Result<Term, ParseError> {
        let mut frames: Vec<Frame> = Vec::new();

        'scan: loop {
            let mut term = match self.scan_one()? {
                ScanStep::Complete(term) => term,
                ScanStep::Descend(frame) => {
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
                    FrameStep::Descend => continue 'scan,
                }
            }
        }
    }

    /// Port of `eiformat`'s dispatch switch. Leaf constructs finish here;
    /// the three collection openers hand a [`Frame`] back to the loop.
    fn scan_one(&mut self) -> Result<ScanStep, ParseError> {
        self.skip_space();
        // End-of-input after skipping whitespace: `eiformat` reaches the
        // NUL terminator and falls to its error arm. We surface this as
        // the dedicated `Empty` kind. This arm runs both for wholly
        // empty input (the common "no argument" case) and whenever an
        // open compound frame asks for its next child and the input has
        // ended, so unterminated `[` / `{` / `#{` input surfaces here
        // too.
        if self.pos >= self.bytes.len() {
            return Err(self.err(ParseErrorKind::Empty));
        }
        match self.cur() {
            b'~' => Err(self.err(ParseErrorKind::UnexpectedByte)),
            b'[' => self.list_open(),
            b'{' => self.tuple_open(),
            b'"' => Ok(ScanStep::Complete(self.pstring()?)),
            b'\'' => Ok(ScanStep::Complete(self.pquotedatom()?)),
            b'#' if self.peek1() == b'{' => self.map_open(),
            c if is_digit(c) => Ok(ScanStep::Complete(self.pdigit()?)),
            c if (c == b'-' || c == b'+') && is_digit(self.peek1()) => {
                Ok(ScanStep::Complete(self.pdigit()?))
            }
            c if is_lower(c) => Ok(ScanStep::Complete(self.patom())),
            _ => Err(self.err(ParseErrorKind::UnexpectedByte)),
        }
    }

    /// Hand a finished child term to the innermost open frame. Each arm
    /// is the tail of the C function that had just returned from its
    /// recursive `eiformat` call, followed by that function's next loop
    /// iteration up to its next recursion point.
    fn frame_accept(&mut self, frame: &mut Frame, term: Term) -> Result<FrameStep, ParseError> {
        match frame {
            Frame::List(f) => {
                if let Some(done) = self.list_accept(f, term)? {
                    return Ok(FrameStep::Complete(done));
                }
                match self.list_advance(f)? {
                    Some(done) => Ok(FrameStep::Complete(done)),
                    None => Ok(FrameStep::Descend),
                }
            }
            Frame::Tuple(elements) => {
                elements.push(term);
                match self.tuple_advance(elements)? {
                    Some(done) => Ok(FrameStep::Complete(done)),
                    None => Ok(FrameStep::Descend),
                }
            }
            Frame::Map(f) => self.map_accept(f, term),
        }
    }

    /// Build a [`ParseError`] at the current cursor.
    fn err(&self, kind: ParseErrorKind) -> ParseError {
        ParseError::new(self.pos.min(self.bytes.len()), kind)
    }

    // -- atoms --------------------------------------------------------

    /// Port of `patom`: a bare atom `[A-Za-z0-9_@]*`, input-byte
    /// length clamped to `MAXATOMLEN-1` (truncate, not fail). The
    /// bytes are read as latin-1 (`ei` encodes with `ERLANG_LATIN1`),
    /// so the `Term::Atom` is built via `Atom::from_latin1`, which
    /// matches `ei`'s on-wire latin1->utf8 conversion.
    fn patom(&mut self) -> Term {
        let start = self.pos;
        loop {
            let c = self.bump();
            if is_alnum(c) || c == b'_' || c == b'@' {
                continue;
            }
            break;
        }
        self.back();
        let mut len = self.pos - start;
        // C: `if (len >= MAXATOMLEN) len = MAXATOMLEN-1;`
        // (MAXATOMLEN = MAX_ATOM_INPUT_BYTES + 1).
        if len > MAX_ATOM_INPUT_BYTES {
            len = MAX_ATOM_INPUT_BYTES;
        }
        atom_from_latin1(&self.bytes[start..start + len])
    }

    /// Port of `pquotedatom`: `'...'`. Escapes are not processed; a
    /// backslash before the closing quote keeps the atom going but
    /// stays a literal byte. Bytes read as latin-1.
    fn pquotedatom(&mut self) -> Result<Term, ParseError> {
        let start = self.pos + 1; // skip opening quote
        self.pos += 1;
        loop {
            let c = self.bump();
            // C: `if (c == 0) return -1;` -- the NUL terminator (end of
            // input, or an embedded NUL) means unterminated. The offset
            // names where the scan gave up: the embedded NUL itself, or
            // end of input.
            if c == 0 {
                return Err(ParseError::new(
                    (self.pos - 1).min(self.bytes.len()),
                    ParseErrorKind::UnterminatedQuotedAtom,
                ));
            }
            if c == b'\'' {
                if self.prev_byte() == b'\\' {
                    continue;
                } else {
                    break;
                }
            }
        }
        // `*fmt - start - 1` worth of bytes (exclude the closing quote).
        let end = self.pos - 1;
        let span = &self.bytes[start..end];
        // Quoted atoms REJECT at >= MAXATOMLEN bytes (unlike bare atoms,
        // which truncate). `pquotedatom` calls `ei_x_encode_atom_len`
        // without the pre-clamp `patom` applies, so
        // `ei_encode_atom_len_as` hits `if (len >= MAXATOMLEN && ...)
        // return -1` (encode_atom.c) for latin-1. MAXATOMLEN = 256, so
        // the reject boundary is span length > MAX_ATOM_INPUT_BYTES (255).
        if span.len() > MAX_ATOM_INPUT_BYTES {
            return Err(ParseError::new(start, ParseErrorKind::AtomTooLong));
        }
        Ok(atom_from_latin1(span))
    }

    /// The byte just before the cursor (`*((*fmt)-1)` in C).
    #[inline]
    fn prev_byte(&self) -> u8 {
        self.bytes.get(self.pos - 1).copied().unwrap_or(0)
    }

    // -- strings ------------------------------------------------------

    /// Port of `pstring`: `"..."`. Escapes are not processed. The byte
    /// span becomes the charlist shape: empty -> `Nil`; otherwise a
    /// proper list of `SmallInteger` byte values. `ei`'s
    /// `ei_encode_string_len` emits NIL / STRING_EXT / LIST_EXT by
    /// byte length; `erly-etf`'s list encoder reproduces the same
    /// split, so the `Term` re-encodes byte-identically.
    fn pstring(&mut self) -> Result<Term, ParseError> {
        let start = self.pos + 1; // skip opening quote
        self.pos += 1;
        loop {
            let c = self.bump();
            // C: `if (c == '\0') return -1;` -- the offset names where the
            // scan gave up: an embedded NUL itself, or end of input.
            if c == 0 {
                return Err(ParseError::new(
                    (self.pos - 1).min(self.bytes.len()),
                    ParseErrorKind::UnterminatedString,
                ));
            }
            if c == b'"' {
                if self.prev_byte() == b'\\' {
                    continue;
                } else {
                    break;
                }
            }
        }
        let end = self.pos - 1; // exclude closing quote
        Ok(charlist(&self.bytes[start..end]))
    }

    // -- numbers ------------------------------------------------------

    /// Port of `pdigit`: optional leading sign, digits, at most one
    /// `.`. Integer path uses C `sscanf("%ld")` semantics (prefix
    /// parse into a platform `long`, saturating on overflow); float
    /// path uses C `sscanf("%lf")`, which DOES consume a trailing
    /// exponent even though the scan loop stops at `e`.
    fn pdigit(&mut self) -> Result<Term, ParseError> {
        let start = self.pos;
        let mut dotp = false;
        if self.cur() == b'-' || self.cur() == b'+' {
            self.pos += 1;
        }
        loop {
            let c = self.bump();
            if is_digit(c) {
                continue;
            } else if !dotp && c == b'.' {
                dotp = true;
                continue;
            } else {
                break;
            }
        }
        self.back();
        let scanned = &self.bytes[start..self.pos];
        if dotp {
            // C `sscanf("%lf", start)` reads from the mantissa START
            // over the full remaining input, consuming a trailing
            // exponent (`1.0e5` -> 100000.0) even though `pdigit`'s
            // scan loop stopped at `e` and the cursor stays there (so
            // the exponent bytes become trailing / re-scanned input,
            // matching `ei`). The VALUE is computed from `start..end`;
            // the CURSOR is left at `self.pos` (the mantissa end).
            let tail = &self.bytes[start..];
            Ok(Term::Float(strtod_value(tail, start)?))
        } else {
            Ok(int_to_term(scan_long(scanned)))
        }
    }

    // -- lists --------------------------------------------------------

    /// `eiformat`'s `[` arm. The cursor stays on the `[`: `plist` reads it
    /// as its first `after` byte, which is what makes `[,1]` a `BadList`.
    fn list_open(&mut self) -> Result<ScanStep, ParseError> {
        let mut f = ListFrame::default();
        match self.list_advance(&mut f)? {
            Some(done) => Ok(ScanStep::Complete(done)),
            None => Ok(ScanStep::Descend(Frame::List(f))),
        }
    }

    /// `plist`'s loop up to its recursion point.
    ///
    /// Returns `Some(term)` when the list closed and `None` when the loop
    /// reached the `_` arm and wants an element; in the latter case
    /// `f.after` records the `after` byte the matching
    /// [`Self::list_accept`] needs.
    fn list_advance(&mut self, f: &mut ListFrame) -> Result<Option<Term>, ParseError> {
        loop {
            let after = self.bump();
            if after == b']' {
                self.back();
            }
            self.skip_space();
            let dispatch = self.bump();
            match dispatch {
                b']' => {
                    if after == b',' {
                        return Err(ParseError::new(self.err_pos(), ParseErrorKind::BadList));
                    }
                    // C appends the empty-list terminator only when
                    // `after != '|'`.
                    if after != b'|' {
                        f.acc.emitted_nil = true;
                    }
                    // `res > 0` exactly when elements were collected: the
                    // proper path pushes one element per iteration before
                    // returning here, and the eager-`|` path returns early
                    // with an explicit 0.
                    let res = f.acc.elements.len();
                    return Ok(Some(finish_list(std::mem::take(&mut f.acc), res)));
                }
                b'|' | b',' => {
                    if after == b'|' || after == b',' {
                        return Err(ParseError::new(self.err_pos(), ParseErrorKind::BadList));
                    }
                }
                _ => {
                    self.back();
                    f.after = after;
                    return Ok(None);
                }
            }
        }
    }

    /// `plist`'s tail after its recursive `eiformat` call returned
    /// `elem`. `Some(term)` closes the list (the eager-`|` improper
    /// form); `None` means the loop continues.
    fn list_accept(&mut self, f: &mut ListFrame, elem: Term) -> Result<Option<Term>, ParseError> {
        if f.after == b'|' {
            // Improper tail (eager `|`): require the next non-space byte
            // to be `]`. `eiformat` returned 0 for the element
            // (ei_x_encode_* returns 0 on success), so `res` becomes 0 and
            // the header is skipped. The element is the improper tail.
            // The cursor sits ON the offending byte (skip_space does not
            // advance past it), so the offset is the cursor itself.
            self.skip_space();
            if self.cur() != b']' {
                return Err(ParseError::new(self.pos, ParseErrorKind::BadList));
            }
            f.acc.elements.push(elem);
            return Ok(Some(finish_list(std::mem::take(&mut f.acc), 0)));
        }
        f.acc.elements.push(elem);
        Ok(None)
    }

    // -- tuples -------------------------------------------------------

    /// `eiformat`'s `{` arm. As with `[`, the cursor stays on the opener:
    /// `ptuple` reads `{` as its first `after`, which is what makes
    /// `{,}` a `BadTuple`.
    fn tuple_open(&mut self) -> Result<ScanStep, ParseError> {
        let mut elements: Vec<Term> = Vec::new();
        match self.tuple_advance(&mut elements)? {
            Some(done) => Ok(ScanStep::Complete(done)),
            None => Ok(ScanStep::Descend(Frame::Tuple(elements))),
        }
    }

    /// `ptuple`'s loop up to its recursion point. `Some(term)` closes the
    /// tuple, `None` asks for another element.
    ///
    /// `ptuple`'s `size` counter is dropped: it only ever tracked
    /// `elements.len()`, and `eiformat` encodes the header for any
    /// `res >= 0`, including arity 0.
    fn tuple_advance(&mut self, elements: &mut Vec<Term>) -> Result<Option<Term>, ParseError> {
        loop {
            let after = self.bump();
            if after == b'}' {
                return Ok(Some(Term::Tuple(std::mem::take(elements))));
            }
            self.skip_space();
            let dispatch = self.bump();
            match dispatch {
                b'}' => {
                    if after == b',' {
                        return Err(ParseError::new(self.err_pos(), ParseErrorKind::BadTuple));
                    }
                    return Ok(Some(Term::Tuple(std::mem::take(elements))));
                }
                b',' => {
                    if after == b',' || after == b'{' {
                        return Err(ParseError::new(self.err_pos(), ParseErrorKind::BadTuple));
                    }
                }
                _ => {
                    self.back();
                    return Ok(None);
                }
            }
        }
    }

    // -- maps ---------------------------------------------------------

    /// `eiformat`'s `#{` arm: consume the opener, then run `pmap`'s
    /// preamble, which closes `#{}` without ever asking for a child.
    fn map_open(&mut self) -> Result<ScanStep, ParseError> {
        self.pos += 2;
        self.skip_space();
        if self.cur() == b'}' {
            self.pos += 1;
            return Ok(ScanStep::Complete(Term::Map(Vec::new())));
        }
        Ok(ScanStep::Descend(Frame::Map(MapFrame::default())))
    }

    /// `pmap`'s body, split at its two recursion points. `pending_key`
    /// says which of the two just returned: `None` means `term` is the
    /// key that was scanned, `Some` means it is the value.
    fn map_accept(&mut self, f: &mut MapFrame, term: Term) -> Result<FrameStep, ParseError> {
        if f.pending_key.is_none() {
            // Lookahead: the cursor sits ON the expected `=>`, so the
            // offset names that byte (err_pos is for a cursor already
            // past the offending byte).
            self.skip_space();
            if !(self.cur() == b'=' && self.peek1() == b'>') {
                return Err(ParseError::new(self.pos, ParseErrorKind::BadMap));
            }
            self.pos += 2;
            f.pending_key = Some(term);
            return Ok(FrameStep::Descend);
        }
        let key = f.pending_key.take().expect("pending_key checked above");
        self.skip_space();
        f.pairs.push((key, term));
        if self.cur() == b'}' {
            self.pos += 1;
            return Ok(FrameStep::Complete(Term::Map(std::mem::take(&mut f.pairs))));
        }
        let c = self.bump();
        if c != b',' {
            return Err(ParseError::new(self.err_pos(), ParseErrorKind::BadMap));
        }
        self.skip_space();
        Ok(FrameStep::Descend)
    }

    /// Offset for an error raised mid-dispatch (cursor sits just past
    /// the offending byte).
    #[inline]
    fn err_pos(&self) -> usize {
        self.pos.saturating_sub(1).min(self.bytes.len())
    }
}

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

/// Turn a finished `plist` walk into the `Term` `eiformat`'s `[` arm
/// would have built. `res` mirrors the C result code the header encoding
/// keys off: a proper list returns its element count (the header is
/// encoded only when `res > 0`), while the eager-`|` improper form and
/// the degenerate empty forms return 0.
///
/// Three resulting `Term` shapes:
/// - `res > 0` (proper list, >= 1 element): `List { elements, Nil }`.
/// - `res == 0` with the nil terminator emitted and no elements: the
///   empty list `[]` -> `Nil` (`ei`: just `NIL_EXT`, no header).
/// - `res == 0` without the nil terminator (the eager-`|` improper form
///   `[H|T]`): the semantically-correct improper cons. `ei` emits the raw
///   element bytes with NO header here (a degenerate encoding that no
///   single ETF term reproduces); we return the correct improper-list
///   `Term` and mark these as value-divergent in the oracle.
fn finish_list(mut acc: ListAcc, res: usize) -> Term {
    if res > 0 {
        // Proper list. The nil-terminator branch always runs for a proper
        // list (it ends at `]` with `after != '|'`).
        Term::List {
            elements: acc.elements,
            tail: Box::new(Term::Nil),
        }
    } else if acc.emitted_nil {
        // res == 0 and the empty-list terminator was emitted: the empty
        // list `[]`. (No elements -- a non-empty list always returns
        // res > 0 via the proper path.)
        debug_assert!(acc.elements.is_empty());
        Term::Nil
    } else if let Some(tail) = acc.elements.pop() {
        // Eager-`|` improper form with a body. acc.elements held the
        // leading elements followed by the improper tail as the last
        // entry; pop it as the tail.
        Term::List {
            elements: acc.elements,
            tail: Box::new(tail),
        }
    } else {
        // Degenerate empty eager-`|` form: `[||]`, `[,|]`. `ei` accepts
        // these (res == 0, no nil emitted, no bytes appended) and emits an
        // EMPTY ei_x_buff. There is no single ETF term for zero bytes;
        // collapse to `Term::Nil` (the natural empty value). Excluded from
        // the oracle with the other eager-`|` degenerate forms.
        Term::Nil
    }
}

/// Build an atom from raw bytes read as latin-1, matching `ei`'s
/// `ERLANG_LATIN1` encoding path. The caller has bounded the input to
/// `MAX_ATOM_INPUT_BYTES` (255) bytes: by truncating (bare atoms)
/// or rejecting (quoted atoms). `Atom::from_latin1` cannot fail
/// for `<= 255` input bytes.
fn atom_from_latin1(bytes: &[u8]) -> Term {
    // from_latin1 rejects > 255 *bytes*; both scan paths bound the span
    // before calling here. The empty-name case (`''` or a zero-length
    // bare run, which `eiformat` does not actually reach) maps to the
    // empty atom.
    Term::Atom(Atom::from_latin1(bytes).expect("atom input clamped to <= 255 latin-1 bytes"))
}

/// Build the charlist `Term` for a byte span (the `ei` string shape).
/// Empty -> `Nil`; otherwise a proper list of `SmallInteger` bytes.
fn charlist(bytes: &[u8]) -> Term {
    if bytes.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: bytes.iter().map(|&b| Term::SmallInteger(b)).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Map a scanned `long` value to the `Term` integer variant whose
/// `erly-etf` encoding matches `ei`'s `ei_encode_long` / `_longlong`
/// threshold table byte-for-byte.
fn int_to_term(value: i64) -> Term {
    if (0..=255).contains(&value) {
        Term::SmallInteger(value as u8)
    } else if (ERL_MIN..=ERL_MAX).contains(&value) {
        // ei: INTEGER_EXT (4-byte big-endian signed). The value is
        // within +-2^27, comfortably inside i32.
        Term::Integer(value as i32)
    } else {
        // ei: SMALL_BIG_EXT -- minimal little-endian base-256 digits
        // with a separate sign byte.
        Term::BigInt(long_to_bigint(value))
    }
}

/// Build a [`BigInt`] from an `i64` using `ei`'s SMALL_BIG layout:
/// sign byte then minimal little-endian magnitude digits.
fn long_to_bigint(value: i64) -> BigInt {
    let sign = if value < 0 {
        Sign::Negative
    } else {
        Sign::Positive
    };
    // `abs` as unsigned to handle i64::MIN without overflow.
    let mut mag = (value as i128).unsigned_abs();
    let mut digits = Vec::new();
    while mag != 0 {
        digits.push((mag & 0xff) as u8);
        mag >>= 8;
    }
    // The values that reach here are non-zero (0 is a SmallInteger), so
    // digits is non-empty.
    BigInt { sign, digits }
}

/// C `sscanf("%ld", ...)` semantics: parse an optional sign and a run
/// of decimal digits as a platform `long` (64-bit here), **saturating**
/// on overflow (glibc clamps to `LONG_MAX` / `LONG_MIN` and sets the
/// conversion as successful). The scanned slice is guaranteed by
/// `pdigit` to be `[sign?] digit+` (no `.`).
fn scan_long(scanned: &[u8]) -> i64 {
    let s = core::str::from_utf8(scanned).unwrap_or("");
    match s.parse::<i64>() {
        Ok(v) => v,
        Err(_) => {
            // Overflow: glibc's strtol-backed sscanf saturates.
            if s.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }
        }
    }
}

/// C `sscanf("%lf", start)` semantics: parse a `double` from the
/// longest valid `strtod` prefix of `tail` (which begins at the
/// mantissa start and runs to end-of-input). `pdigit` only reaches
/// here when it saw a `.`, so a valid mantissa prefix always exists.
/// The prefix may include a trailing exponent (`1.0e5` -> 100000.0).
///
/// [`strtod_prefix_len`] measures the prefix `strtod` would consume, and
/// `f64::from_str` converts it. `from_str` accepts exactly that grammar
/// for the finite decimal forms `ei` produces (sign, digits, `.`,
/// `e`/`E`, exponent sign, exponent digits). The word spellings `inf`,
/// `infinity`, and `nan` are accepted by both grammars, so they are not
/// a difference between them; the one directional difference is hex
/// floats, which `strtod` takes and `from_str` rejects
/// (`"0x1p3".parse::<f64>()` is `Err`). Neither case is reachable here:
/// the prefix scanner yields only decimal digits, and the `.`-gated
/// `pdigit` entry could not deliver a word or an `0x` prefix, so the
/// two agree on everything this function is handed.
///
/// # Overflow
///
/// Rust's `f64::from_str` returns `Ok(inf)` on overflow, not `Err`, so
/// `1.0e999` converts to infinity rather than failing. That matches C
/// `strtod`, which returns `HUGE_VAL` and sets `ERANGE` while still
/// reporting a successful conversion to `sscanf`.
///
/// `ei` then rejects the value: `pdigit` hands the double to
/// `ei_x_encode_double`, and `ei_encode_double` returns `-1` for any
/// non-finite input ("Erlang does not handle Inf and NaN",
/// `lib/erl_interface/src/encode/encode_double.c`). So does the BEAM's
/// own ETF decoder, and so does `EtfFloat`. Surfacing
/// [`ParseErrorKind::BadFloat`] is therefore parity with `ei`, not a
/// divergence from it -- and the alternative, shortening the prefix
/// until it parses finite, would fabricate a truncated mantissa from
/// input the upstream refuses outright.
fn strtod_value(tail: &[u8], offset: usize) -> Result<EtfFloat, ParseError> {
    // The prefix is pure ASCII, so slicing `tail` at its length always
    // lands on a char boundary even when the input carries multibyte
    // UTF-8 after the number (e.g. `1.0é`).
    let len = strtod_prefix_len(tail);
    let value = core::str::from_utf8(&tail[..len])
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| ParseError::new(offset, ParseErrorKind::BadFloat))?;
    EtfFloat::try_from(value).map_err(|_| ParseError::new(offset, ParseErrorKind::BadFloat))
}

/// Length of the prefix of `s` that C `strtod` consumes for a decimal
/// float, in bytes:
///
/// ```text
/// [+-]? ( digit* ('.' digit*)? )  ( [eE] [+-]? digit+ )?
/// ```
///
/// with at least one digit required in the mantissa. An exponent marker
/// not followed by digits is not part of the number (`strtod` backs up to
/// the mantissa for `1.0e`, and so does this), and a second `.` ends it.
/// `0` means no float prefix at all.
///
/// This is a single forward pass. The obvious alternative -- shorten the
/// candidate by one byte and re-run `f64::from_str` until it succeeds --
/// is quadratic on adversarial input: `1.` + 30k digits + `e` + 30k `+`
/// makes every one of the 30k attempts rescan the whole mantissa before
/// failing on the exponent. That shape took 118 ms for a 60 KB input.
fn strtod_prefix_len(s: &[u8]) -> usize {
    let digits_from = |i: &mut usize| {
        let start = *i;
        while matches!(s.get(*i), Some(b'0'..=b'9')) {
            *i += 1;
        }
        *i - start
    };

    let mut i = 0;
    if matches!(s.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut mantissa_digits = digits_from(&mut i);
    if s.get(i) == Some(&b'.') {
        i += 1;
        mantissa_digits += digits_from(&mut i);
    }
    if mantissa_digits == 0 {
        return 0;
    }
    let mantissa_end = i;

    // The exponent joins the number only if it has at least one digit.
    if matches!(s.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits_from(&mut i) > 0 {
            return i;
        }
    }
    mantissa_end
}
