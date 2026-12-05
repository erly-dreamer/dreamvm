//! The `io_lib:format/2` (= `fwrite/2`) control-sequence interpreter.
//!
//! Matches OTP observable `io_lib_format` control-sequence parsing
//! (width / adjust / precision / pad / modifiers / control char) and
//! rendering behavior.
//!
//! The interpreter is a single linear pass over the format string. Unlike
//! OTP's two-pass `build` (which exists to apportion a `chars_limit` budget
//! across `~p`/`~s` fields), this renderer works directly: `chars_limit` is
//! not supported, so the apportioning machinery is unnecessary. On the
//! parent module's documented surface (single-line `~p`, no `chars_limit`)
//! the pass matches OTP's output; [`MAX_RENDERED_OUTPUT_UNITS`] is this
//! module's own retained-output policy, applied where OTP would keep
//! going.

use std::borrow::Cow;

use smallvec::SmallVec;

use crate::Term;

use super::error::IoLibError;
use super::float;
use super::write::{self, NodeChannelResolver, PrintableRange};

/// Cumulative budget for retained output units.
const MAX_RENDERED_OUTPUT_UNITS: usize = 16 * 1024 * 1024;

/// Field-width adjustment.
#[derive(Clone, Copy, PartialEq)]
enum Adjust {
    Left,
    Right,
}

/// A parsed control sequence (OTP's `format_spec` map). The `k` modifier
/// maps to [`Spec::map_sort`] (`maps_order => ordered`); `K` (a custom
/// ordering fun / `reversed`) remains out of scope.
struct Spec<'a> {
    width: Option<i32>,
    adjust: Adjust,
    precision: Option<i32>,
    /// OTP accepts any term in the pad slot. The term is only interpreted as
    /// output chardata when a field actually needs padding.
    pad: Cow<'a, Term>,
    /// `true` for the `t` (unicode) modifier. Affects `~c` byte-masking and
    /// `~s`/`~p` string handling; the renderer is otherwise codepoint-based.
    unicode: bool,
    /// `false` when the `l` modifier disables `~p` string detection.
    strings: bool,
    /// `true` for the `k` modifier (`maps_order => ordered`): map entries in
    /// `~w`/`~W`/`~p`/`~P` render sorted by key in Erlang term order rather
    /// than in the `Term::Map` iteration order.
    map_sort: bool,
    control: char,
    /// Byte offset of the `~` that opened this control sequence. Carried so
    /// `UnknownControl` can report the real position rather than a hardcoded
    /// 0, and so it anchors on the same byte `UnterminatedControl` does.
    cseq_start: usize,
}

enum RawFieldValue<'a> {
    /// A digit run. `None` means it exceeded `i64`, which is still acceptable
    /// for metadata ignored by the eventual control.
    Literal(Option<i64>),
    /// An argument-supplied integer retained exactly until control semantics
    /// determine whether narrowing is needed.
    Dynamic(&'a Term),
}

/// Render `format` against `args`. Entry point for `io_lib:format/2`.
///
/// Uses the default host printable range ([`PrintableRange::Latin1`], i.e.
/// `+pc latin1`). Callers that honour `+pc unicode` use
/// [`format_with_printable_range`].
///
/// # Errors
///
/// Returns an [`IoLibError`] when the format string contains an
/// unterminated or unrecognised control sequence, when the arguments do
/// not match the control sequences (wrong count, wrong type, or a value
/// out of range), or when a nested chardata argument is malformed.
pub fn format(format: &str, args: &[Term]) -> Result<String, IoLibError> {
    format_with_printable_range(format, args, PrintableRange::Latin1)
}

/// Render `format` with the runtime channel number for every identity node.
///
/// OTP prints the current node as channel `0` and a remote node as its
/// dist-table atom index. Neither value is part of ETF identity data, so a
/// runtime that owns that table supplies it through `node_channel`. The
/// callback receives the canonical node name and returns `None` when the node
/// has no channel in that runtime. Pids, ports, and references at any nesting
/// depth use the callback.
///
/// # Errors
///
/// Returns an [`IoLibError`] under the same conditions as [`format()`], or
/// [`IoLibError::MissingIdentityNodeChannel`] when the resolver returns
/// `None` for a node reached anywhere in the rendered term graph.
pub fn format_with_node_channels(
    format: &str,
    args: &[Term],
    node_channel: impl Fn(&str) -> Option<u32>,
) -> Result<String, IoLibError> {
    render_chardata(format, args, PrintableRange::Latin1, Some(&node_channel))?.into_string()
}

/// Render `format` to flattened OTP chardata.
///
/// Unlike the owned-`String` [`format()`] convenience surface, this preserves
/// every integer produced by unicode `~tc`, including negative integers,
/// surrogates, and values above U+10FFFF. That matches
/// `io_lib_format:char/5`; validation belongs to the unicode io device that
/// later consumes the chardata.
pub fn format_chardata(format: &str, args: &[Term]) -> Result<Term, IoLibError> {
    format_chardata_with_printable_range(format, args, PrintableRange::Latin1)
}

/// Render `format` against `args` with an explicit host [`PrintableRange`].
///
/// `range` mirrors `io:printable_range/0` (the `+pc` emulator flag): the
/// `t`-modified controls (`~tp`/`~tP`) treat the wider Unicode printable set
/// as strings when `range` is [`PrintableRange::Unicode`]; plain `~p`/`~P`
/// are always Latin-1 regardless (OTP `io_lib_pretty.erl` routing).
///
/// # Errors
///
/// Returns an [`IoLibError`] under the same conditions as [`format()`]: a
/// malformed format string, an argument count or type mismatch, a value
/// out of range, or a malformed nested chardata argument.
pub fn format_with_printable_range(
    format: &str,
    args: &[Term],
    range: PrintableRange,
) -> Result<String, IoLibError> {
    render_chardata(format, args, range, None)?.into_string()
}

/// Render `format` to flattened OTP chardata with an explicit host printable
/// range.
///
/// This is the chardata counterpart of [`format_with_printable_range`]. It
/// preserves non-scalar integers from unicode `~tc` for the downstream io
/// device to validate.
pub fn format_chardata_with_printable_range(
    format: &str,
    args: &[Term],
    range: PrintableRange,
) -> Result<Term, IoLibError> {
    render_chardata(format, args, range, None)?.into_term()
}

fn render_chardata(
    format: &str,
    args: &[Term],
    range: PrintableRange,
    node_channel: Option<NodeChannelResolver<'_>>,
) -> Result<RenderedChardata, IoLibError> {
    let bytes = format.as_bytes();
    let mut out = RenderedChardata::default();
    let mut arg_idx = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        if c != b'~' {
            let literal_start = i;
            let literal_len = bytes[i..]
                .iter()
                .position(|&byte| byte == b'~')
                .unwrap_or(bytes.len() - i);
            i += literal_len;
            // ASCII `~` always starts on a UTF-8 boundary, as does the end.
            out.push_str(&format[literal_start..i]);
            out.check_limit()?;
            continue;
        }
        // Control sequence beginning at the `~`.
        let cseq_start = i;
        i += 1; // consume `~`
        let (spec, next_i) = collect_cseq(format, i, args, &mut arg_idx, cseq_start)?;
        i = next_i;
        render_control(&mut out, &spec, args, &mut arg_idx, range, node_channel)?;
        out.check_limit()?;
    }

    if arg_idx != args.len() {
        return Err(IoLibError::TooManyArguments {
            extra: args.len() - arg_idx,
        });
    }
    Ok(out)
}

#[derive(Default)]
struct RenderedChardata {
    pieces: Vec<ChardataPiece>,
    output_units: usize,
    limit_exceeded_at: Option<usize>,
}

enum ChardataPiece {
    Text(String),
    Term(Term),
}

impl RenderedChardata {
    fn fits_budget(&mut self, units: usize) -> bool {
        if self.limit_exceeded_at.is_some() {
            return false;
        }
        let attempted = self.output_units.saturating_add(units);
        if attempted > MAX_RENDERED_OUTPUT_UNITS {
            self.limit_exceeded_at = Some(attempted);
            return false;
        }
        true
    }

    fn charge(&mut self, units: usize) -> bool {
        if !self.fits_budget(units) {
            return false;
        }
        self.output_units += units;
        true
    }

    fn check_limit(&self) -> Result<(), IoLibError> {
        if let Some(attempted) = self.limit_exceeded_at {
            Err(IoLibError::RenderedOutputLimitExceeded {
                attempted,
                limit: MAX_RENDERED_OUTPUT_UNITS,
            })
        } else {
            Ok(())
        }
    }

    fn push_str(&mut self, text: &str) {
        if text.is_empty() || !self.charge(text.chars().count()) {
            return;
        }
        if let Some(ChardataPiece::Text(last)) = self.pieces.last_mut() {
            last.push_str(text);
        } else {
            self.pieces.push(ChardataPiece::Text(text.to_owned()));
        }
    }

    fn push_repeated_integer(&mut self, value: &Term, count: i32) {
        self.push_repeated_term(value, count);
    }

    fn push_repeated_term(&mut self, value: &Term, count: i32) {
        let count = count.max(0) as usize;
        let units = term_clone_units(value).saturating_mul(count);
        if !self.charge(units) {
            return;
        }
        self.pieces
            .extend(std::iter::repeat_with(|| ChardataPiece::Term(value.clone())).take(count));
    }

    fn push_repeated_char(&mut self, value: char, count: i32) {
        let count = count.max(0) as usize;
        if count > 0 && self.charge(count) {
            match self.pieces.last_mut() {
                Some(ChardataPiece::Text(last)) => {
                    last.extend(std::iter::repeat_n(value, count));
                }
                _ => self.pieces.push(ChardataPiece::Text(
                    std::iter::repeat_n(value, count).collect(),
                )),
            }
        }
    }

    fn into_string(mut self) -> Result<String, IoLibError> {
        self.check_limit()?;
        if let [ChardataPiece::Text(text)] = self.pieces.as_mut_slice() {
            return Ok(std::mem::take(text));
        }

        let mut out = String::new();
        let mut pending = None;
        for piece in &self.pieces {
            match piece {
                ChardataPiece::Text(text) => {
                    if let Some((source, _)) = pending {
                        return Err(invalid_output_chardata(source));
                    }
                    out.push_str(text);
                }
                ChardataPiece::Term(value) => {
                    append_rendered_term(value, &mut out, &mut pending).ok_or_else(|| {
                        if let Some((source, _)) = &pending {
                            invalid_output_chardata(source)
                        } else if matches!(
                            value,
                            Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
                        ) {
                            IoLibError::InvalidUnicodeCodepoint {
                                value: value.clone(),
                            }
                        } else {
                            invalid_output_chardata(value)
                        }
                    })?;
                }
            }
        }
        if let Some((source, _)) = pending {
            return Err(invalid_output_chardata(source));
        }
        Ok(out)
    }

    fn into_term(self) -> Result<Term, IoLibError> {
        self.check_limit()?;
        let mut elements = Vec::new();
        for piece in self.pieces {
            match piece {
                ChardataPiece::Text(text) => {
                    elements.extend(text.chars().map(scalar_term));
                }
                ChardataPiece::Term(value) => flatten_rendered_list(value, &mut elements)?,
            }
        }
        if elements.is_empty() {
            Ok(Term::Nil)
        } else {
            Ok(Term::List {
                elements,
                tail: Box::new(Term::Nil),
            })
        }
    }
}

/// Apply the `lists:flatten/1` step in the public `format_chardata` contract.
/// Binaries and all other non-list leaves remain exact terms; proper nested
/// lists disappear into the surrounding flat list, and improper list tails
/// are typed errors rather than silently becoming ordinary elements.
///
/// One open list holds one owned element iterator and its tail, so a long
/// list streams into `out` element by element instead of being queued whole.
fn flatten_rendered_list(value: Term, out: &mut Vec<Term>) -> Result<(), IoLibError> {
    struct Frame {
        elements: std::vec::IntoIter<Term>,
        tail: Term,
    }

    let mut frames: Vec<Frame> = Vec::new();
    let mut current = Some(value);
    loop {
        let mut element = match current.take() {
            Some(term) => term,
            None => {
                let Some(frame) = frames.last_mut() else {
                    return Ok(());
                };
                match frame.elements.next() {
                    Some(element) => element,
                    None => {
                        // Elements of this list are consumed in order;
                        // only now is the tail validated.
                        let Frame { tail, .. } = frames.pop().expect("checked non-empty above");
                        match tail {
                            Term::Nil => continue,
                            tail @ Term::List { .. } => {
                                current = Some(tail);
                                continue;
                            }
                            tail => return Err(IoLibError::InvalidOutputChardata { value: tail }),
                        }
                    }
                }
            }
        };
        match &mut element {
            Term::Nil => {}
            Term::List { elements, tail } => frames.push(Frame {
                elements: std::mem::take(elements).into_iter(),
                tail: *std::mem::replace(tail, Box::new(Term::Nil)),
            }),
            _ => out.push(element),
        }
    }
}

fn scalar_term(value: char) -> Term {
    let value = value as u32;
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else {
        Term::Integer(value as i32)
    }
}

/// Conservative allocation footprint for cloning one exact chardata term.
///
/// Every term node is one unit, and owned byte payloads add one unit per
/// byte. This is deliberately about the clone performed when
/// [`RenderedChardata::push_repeated_term`] inserts the value, not whether
/// the value will later prove to be valid device chardata.
fn term_clone_units(term: &Term) -> usize {
    let over_limit = MAX_RENDERED_OUTPUT_UNITS + 1;
    let mut units = 0usize;
    let mut pending = vec![term];
    while let Some(term) = pending.pop() {
        units = units.saturating_add(1);
        if units > MAX_RENDERED_OUTPUT_UNITS {
            return over_limit;
        }
        match term {
            Term::BigInt(value) => units = units.saturating_add(value.digits.len()),
            Term::Tuple(elements) => {
                if elements.len() > MAX_RENDERED_OUTPUT_UNITS.saturating_sub(units) {
                    return over_limit;
                }
                pending.extend(elements);
            }
            Term::List { elements, tail } => {
                if elements.len().saturating_add(1)
                    > MAX_RENDERED_OUTPUT_UNITS.saturating_sub(units)
                {
                    return over_limit;
                }
                pending.push(tail);
                pending.extend(elements);
            }
            Term::Binary(bytes) => units = units.saturating_add(bytes.len()),
            Term::BitBinary(bytes) => units = units.saturating_add(bytes.bytes().len()),
            Term::Map(pairs) => {
                let children = pairs.len().saturating_mul(2);
                if children > MAX_RENDERED_OUTPUT_UNITS.saturating_sub(units) {
                    return over_limit;
                }
                for (key, value) in pairs {
                    pending.push(key);
                    pending.push(value);
                }
            }
            Term::NativeRecord(record) => {
                if record.fields.len() > MAX_RENDERED_OUTPUT_UNITS.saturating_sub(units) {
                    return over_limit;
                }
                pending.extend(record.fields.iter().map(|(_, value)| value));
            }
            Term::NewFun(fun) => {
                if fun.free_vars.len() > MAX_RENDERED_OUTPUT_UNITS.saturating_sub(units) {
                    return over_limit;
                }
                pending.extend(&fun.free_vars);
            }
            Term::SmallInteger(_)
            | Term::Integer(_)
            | Term::Float(_)
            | Term::Atom(_)
            | Term::Nil
            | Term::Pid(_)
            | Term::Port(_)
            | Term::Reference(_)
            | Term::Export(_) => {}
        }
        if units > MAX_RENDERED_OUTPUT_UNITS {
            return over_limit;
        }
    }
    units
}

fn integer_scalar(value: &Term) -> Option<char> {
    match value {
        Term::SmallInteger(value) => char::from_u32(u32::from(*value)),
        Term::Integer(value) => u32::try_from(*value).ok().and_then(char::from_u32),
        Term::BigInt(value) => bigint_scalar(value),
        _ => None,
    }
}

fn bigint_scalar(value: &crate::BigInt) -> Option<char> {
    let significant = value
        .digits
        .iter()
        .rposition(|digit| *digit != 0)
        .map_or(&[][..], |last| &value.digits[..=last]);
    if significant.is_empty() {
        return Some('\0');
    }
    if value.sign == crate::Sign::Negative || significant.len() > 3 {
        return None;
    }
    let magnitude = significant
        .iter()
        .rev()
        .fold(0_u32, |value, digit| (value << 8) | u32::from(*digit));
    char::from_u32(magnitude)
}

fn invalid_output_chardata(value: &Term) -> IoLibError {
    IoLibError::InvalidOutputChardata {
        value: value.clone(),
    }
}

type PendingUtf8<'a> = Option<(&'a Term, SmallVec<[u8; 4]>)>;

fn append_rendered_term<'a>(
    term: &'a Term,
    out: &mut String,
    pending: &mut PendingUtf8<'a>,
) -> Option<()> {
    struct ListFrame<'a> {
        elements: &'a [Term],
        next: usize,
        tail: &'a Term,
    }

    let mut frames = Vec::<ListFrame<'_>>::new();
    let mut current = Some(term);
    loop {
        if let Some(item) = current.take() {
            match item {
                Term::Nil => {}
                Term::Binary(bytes) => append_rendered_utf8(bytes, term, out, pending)?,
                Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => {
                    if pending.is_some() {
                        return None;
                    }
                    out.push(integer_scalar(item)?);
                }
                Term::List { elements, tail } => {
                    if let Some(first) = elements.first() {
                        frames.push(ListFrame {
                            elements,
                            next: 1,
                            tail,
                        });
                        current = Some(first);
                        continue;
                    }
                    match tail.as_ref() {
                        Term::Nil => {}
                        tail @ (Term::Binary(_) | Term::List { .. }) => {
                            current = Some(tail);
                            continue;
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        loop {
            let Some(frame) = frames.last_mut() else {
                return Some(());
            };
            if frame.next < frame.elements.len() {
                current = Some(&frame.elements[frame.next]);
                frame.next += 1;
                break;
            }
            let tail = frame.tail;
            frames.pop();
            match tail {
                Term::Nil => {}
                tail @ (Term::Binary(_) | Term::List { .. }) => {
                    current = Some(tail);
                    break;
                }
                _ => return None,
            }
        }
    }
}

fn append_rendered_utf8<'a>(
    mut remaining: &[u8],
    term: &'a Term,
    out: &mut String,
    pending: &mut PendingUtf8<'a>,
) -> Option<()> {
    if let Some((_, bytes)) = pending {
        let sequence_len = match bytes[0] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => unreachable!("UTF-8 validator identified an incomplete scalar"),
        };
        let taken = (sequence_len - bytes.len()).min(remaining.len());
        bytes.extend_from_slice(&remaining[..taken]);
        remaining = &remaining[taken..];
        if bytes.len() < sequence_len {
            return Some(());
        }
        out.push_str(std::str::from_utf8(bytes).ok()?);
        *pending = None;
    }
    match std::str::from_utf8(remaining) {
        Ok(text) => out.push_str(text),
        Err(error) => {
            let valid = error.valid_up_to();
            out.push_str(std::str::from_utf8(&remaining[..valid]).ok()?);
            if error.error_len().is_some() {
                return None;
            }
            *pending = Some((term, SmallVec::from_slice(&remaining[valid..])));
        }
    }
    Some(())
}

/// Parse one control sequence (everything after the `~`). Mirrors
/// `collect_cseq`: field width, precision, pad char, modifiers, control char.
fn collect_cseq<'a>(
    fmt: &str,
    mut i: usize,
    args: &'a [Term],
    arg_idx: &mut usize,
    cseq_start: usize,
) -> Result<(Spec<'a>, usize), IoLibError> {
    let bytes = fmt.as_bytes();

    // Field width: optional leading `-`, then `*` (argument) or digits. Keep
    // the integer exact until the control is known: `~i` consumes but ignores
    // both fields, including arbitrary-precision integers.
    let mut neg = false;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    }
    let (raw_width, ni) = field_value(fmt, i, args, arg_idx)?;
    i = ni;

    // Precision: `.` then `*` or digits.
    let mut raw_precision = None;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let (p, ni) = field_value(fmt, i, args, arg_idx)?;
        i = ni;
        raw_precision = p;
    }

    // Pad char: `.` then `*` (argument) or a literal char.
    let mut pad = Cow::Owned(scalar_term(' '));
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        if i < bytes.len() && bytes[i] == b'*' {
            i += 1;
            let arg = take_arg(args, arg_idx, '.')?;
            pad = Cow::Borrowed(arg);
        } else {
            if i >= bytes.len() {
                return Err(IoLibError::UnterminatedControl { offset: cseq_start });
            }
            let ch = next_char(fmt, i);
            pad = Cow::Owned(scalar_term(ch));
            i += ch.len_utf8();
        }
    }

    // Modifiers: `t` (unicode), `l` (no string detection), `k` (maps_order
    // => ordered). `K` (a custom ordering fun / `reversed`) stays out of
    // scope; it consumes an argument we cannot interpret, so it falls through
    // as an unrecognised control char and errors.
    let mut unicode = false;
    let mut strings = true;
    let mut map_sort = false;
    loop {
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b't' => {
                unicode = true;
                i += 1;
            }
            b'l' => {
                strings = false;
                i += 1;
            }
            b'k' => {
                // maps_order => ordered: sort map entries by key in Erlang
                // exact key order at render time.
                map_sort = true;
                i += 1;
            }
            _ => break,
        }
    }

    // Control char.
    if i >= bytes.len() {
        return Err(IoLibError::UnterminatedControl { offset: cseq_start });
    }
    let control = next_char(fmt, i);
    i += control.len_utf8();

    let (width, adjust) = if control == 'i' {
        (None, Adjust::Right)
    } else {
        resolve_width(raw_width, neg)?
    };
    let precision = if matches!(control, 'i' | 'n') {
        None
    } else {
        resolve_precision(raw_precision)?
    };

    if let Some(value) = precision
        && value < 0
        && matches!(
            control,
            '~' | 'c'
                | 's'
                | 'w'
                | 'p'
                | 'W'
                | 'P'
                | 'e'
                | 'f'
                | 'g'
                | 'b'
                | 'B'
                | 'x'
                | 'X'
                | '+'
                | '#'
        )
    {
        return Err(IoLibError::BadPrecision {
            control,
            value: i64::from(value),
            expected: "a non-negative integer",
        });
    }

    Ok((
        Spec {
            width,
            adjust,
            precision,
            pad,
            unicode,
            strings,
            map_sort,
            control,
            cseq_start,
        },
        i,
    ))
}

/// `field_value`: `*` consumes an integer argument; a digit run is a literal;
/// otherwise no field value.
fn field_value<'a>(
    fmt: &str,
    i: usize,
    args: &'a [Term],
    arg_idx: &mut usize,
) -> Result<(Option<RawFieldValue<'a>>, usize), IoLibError> {
    let bytes = fmt.as_bytes();
    if i < bytes.len() && bytes[i] == b'*' {
        let arg = take_arg(args, arg_idx, '*')?;
        if !matches!(
            arg,
            Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
        ) {
            return Err(IoLibError::BadModifierArgument {
                got: crate::describe_term(arg),
            });
        }
        return Ok((Some(RawFieldValue::Dynamic(arg)), i + 1));
    }
    if i < bytes.len() && bytes[i].is_ascii_digit() {
        let mut j = i;
        let mut v = Some(0_i64);
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            v = v
                .and_then(|value| value.checked_mul(10))
                .and_then(|value| value.checked_add(i64::from(bytes[j] - b'0')));
            j += 1;
        }
        return Ok((Some(RawFieldValue::Literal(v)), j));
    }
    Ok((None, i))
}

fn resolve_width(
    raw: Option<RawFieldValue<'_>>,
    negate: bool,
) -> Result<(Option<i32>, Adjust), IoLibError> {
    let Some(raw) = raw else {
        return Ok((None, Adjust::Right));
    };
    let value = resolve_field_i64(raw)?;
    let signed = if negate {
        value.checked_neg().ok_or(IoLibError::FieldValueOverflow {
            control: '*',
            value,
        })?
    } else {
        value
    };
    let (magnitude, adjust) = if signed < 0 {
        (
            signed.checked_neg().ok_or(IoLibError::FieldValueOverflow {
                control: '*',
                value: signed,
            })?,
            Adjust::Left,
        )
    } else {
        (signed, Adjust::Right)
    };
    let magnitude = i32::try_from(magnitude).map_err(|_| IoLibError::FieldValueOverflow {
        control: '*',
        value: magnitude,
    })?;
    Ok((Some(magnitude), adjust))
}

fn resolve_precision(raw: Option<RawFieldValue<'_>>) -> Result<Option<i32>, IoLibError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value = resolve_field_i64(raw)?;
    let value = i32::try_from(value).map_err(|_| IoLibError::FieldValueOverflow {
        control: '*',
        value,
    })?;
    Ok(Some(value))
}

fn resolve_field_i64(raw: RawFieldValue<'_>) -> Result<i64, IoLibError> {
    match raw {
        RawFieldValue::Literal(Some(value)) => Ok(value),
        // The digit run overflowed i64 during the scan, so no truthful
        // value exists to report.
        RawFieldValue::Literal(None) => Err(IoLibError::FieldValueUnrepresentable),
        RawFieldValue::Dynamic(value) => int_arg(value, '*'),
    }
}

/// Dispatch and render a single control sequence.
fn render_control(
    out: &mut RenderedChardata,
    spec: &Spec<'_>,
    args: &[Term],
    arg_idx: &mut usize,
    range: PrintableRange,
    node_channel: Option<NodeChannelResolver<'_>>,
) -> Result<(), IoLibError> {
    let c = spec.control;
    match c {
        '~' => {
            push_char_field(out, '~', spec)?;
        }
        'n' => {
            push_newline_field(out, spec)?;
        }
        'i' => {
            // Ignore the next argument.
            take_arg(args, arg_idx, 'i')?;
        }
        'c' => {
            let arg = take_arg(args, arg_idx, 'c')?;
            if spec.unicode {
                if !matches!(
                    arg,
                    Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
                ) {
                    return Err(IoLibError::wrong_type('c', "an integer", arg));
                }
                push_unicode_char_field(out, arg, spec)?;
            } else {
                let ch = integer_latin1_byte(arg, 'c')? as char;
                push_char_field(out, ch, spec)?;
            }
        }
        's' => {
            let arg = take_arg(args, arg_idx, 's')?;
            let s = string_arg(arg, spec.unicode)?;
            push_string_field(out, &s, spec)?;
        }
        'w' => {
            let arg = take_arg(args, arg_idx, 'w')?;
            let s = match node_channel {
                None => write::write_mode(arg, -1, spec.unicode, spec.map_sort),
                Some(resolve) => write::write_mode_with_node_channels(
                    arg,
                    -1,
                    spec.unicode,
                    spec.map_sort,
                    Some(resolve),
                )?,
            };
            push_term_field(out, &s, spec)?;
        }
        'W' => {
            let arg = take_arg(args, arg_idx, 'W')?;
            let depth_arg = take_arg(args, arg_idx, 'W')?;
            let dv = int_arg(depth_arg, 'W')?;
            let depth = i32::try_from(dv).map_err(|_| IoLibError::FieldValueOverflow {
                control: 'W',
                value: dv,
            })?;
            let s = match node_channel {
                None => write::write_mode(arg, depth, spec.unicode, spec.map_sort),
                Some(resolve) => write::write_mode_with_node_channels(
                    arg,
                    depth,
                    spec.unicode,
                    spec.map_sort,
                    Some(resolve),
                )?,
            };
            push_term_field(out, &s, spec)?;
        }
        'p' => {
            let arg = take_arg(args, arg_idx, 'p')?;
            let s = match node_channel {
                None => write::print_single_line(
                    arg,
                    -1,
                    spec.strings,
                    spec.unicode,
                    spec.map_sort,
                    range,
                ),
                Some(resolve) => write::print_single_line_with_node_channels(
                    arg,
                    -1,
                    spec.strings,
                    spec.unicode,
                    spec.map_sort,
                    range,
                    Some(resolve),
                )?,
            };
            push_term_field(out, &s, spec)?;
        }
        'P' => {
            let arg = take_arg(args, arg_idx, 'P')?;
            let depth_arg = take_arg(args, arg_idx, 'P')?;
            let dv = int_arg(depth_arg, 'P')?;
            let depth = i32::try_from(dv).map_err(|_| IoLibError::FieldValueOverflow {
                control: 'P',
                value: dv,
            })?;
            let s = match node_channel {
                None => write::print_single_line(
                    arg,
                    depth,
                    spec.strings,
                    spec.unicode,
                    spec.map_sort,
                    range,
                ),
                Some(resolve) => write::print_single_line_with_node_channels(
                    arg,
                    depth,
                    spec.strings,
                    spec.unicode,
                    spec.map_sort,
                    range,
                    Some(resolve),
                )?,
            };
            push_term_field(out, &s, spec)?;
        }
        'e' | 'f' | 'g' => {
            let control = spec.control;
            let value = float_arg(take_arg(args, arg_idx, control)?, control)?;
            let precision = spec.precision.unwrap_or(6);
            let minimum = if control == 'e' { 2 } else { 1 };
            if precision < minimum {
                return Err(IoLibError::BadPrecision {
                    control,
                    value: i64::from(precision),
                    expected: if control == 'e' { ">= 2" } else { ">= 1" },
                });
            }
            let render = match control {
                'e' => float::float_e,
                'f' => float::float_f,
                _ => float::float_g,
            };
            push_fixed_float_field(out, value, precision, render, spec)?;
        }
        'b' => integer_radix(out, spec, args, arg_idx, 'b', false, true)?,
        'B' => integer_radix(out, spec, args, arg_idx, 'B', false, false)?,
        'x' => {
            let arg = take_arg(args, arg_idx, 'x')?;
            let prefix_arg = take_arg(args, arg_idx, 'x')?;
            let prefix = prefix_arg_to_string(prefix_arg, 'x')?;
            integer_with_prefix(out, spec, arg, 'x', &prefix, true)?;
        }
        'X' => {
            let arg = take_arg(args, arg_idx, 'X')?;
            let prefix_arg = take_arg(args, arg_idx, 'X')?;
            let prefix = prefix_arg_to_string(prefix_arg, 'X')?;
            integer_with_prefix(out, spec, arg, 'X', &prefix, false)?;
        }
        '+' => integer_radix(out, spec, args, arg_idx, '+', true, true)?,
        '#' => integer_radix(out, spec, args, arg_idx, '#', true, false)?,
        other => {
            return Err(IoLibError::UnknownControl {
                control: other,
                offset: spec.cseq_start,
            });
        }
    }
    Ok(())
}

/// Unicode `io_lib_format:char/5` field handling. `C` deliberately remains
/// an integer: OTP repeats and pads it without applying Unicode scalar-value
/// validation at this layer.
fn push_unicode_char_field(
    out: &mut RenderedChardata,
    code: &Term,
    spec: &Spec<'_>,
) -> Result<(), IoLibError> {
    let (data_count, pad_count) = match (spec.width, spec.precision) {
        (None, None) => (1, 0),
        (Some(field), None) => (field, 0),
        (None, Some(precision)) => (precision, 0),
        (Some(field), Some(precision)) if field >= precision => (
            precision,
            checked_field_difference(field, precision, spec.control)?,
        ),
        (Some(width), Some(precision)) => {
            return Err(IoLibError::FieldWidthBelowPrecision {
                control: spec.control,
                width,
                precision,
            });
        }
    };

    if spec.adjust == Adjust::Right {
        push_padding(out, &spec.pad, pad_count);
    }
    out.push_repeated_integer(code, data_count);
    if spec.adjust == Adjust::Left {
        push_padding(out, &spec.pad, pad_count);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Integer directives
// ---------------------------------------------------------------------------

/// `~b`/`~B`/`~+`/`~#`: render an integer in the precision-supplied base.
/// `self_prefix` true means prepend "<base>#" (the `~+`/`~#` forms).
fn integer_radix(
    out: &mut RenderedChardata,
    spec: &Spec<'_>,
    args: &[Term],
    arg_idx: &mut usize,
    control: char,
    self_prefix: bool,
    lowercase: bool,
) -> Result<(), IoLibError> {
    let arg = take_arg(args, arg_idx, control)?;
    let base = base_from_precision(spec.precision, control)?;
    let mut digits = render_integer_radix(arg, base, lowercase, control)?;
    if self_prefix {
        insert_base_prefix(&mut digits, base);
    }
    push_term_field_no_precision(out, &digits, spec)?;
    Ok(())
}

/// `~x`/`~X`: integer with a caller-supplied prefix.
fn integer_with_prefix(
    out: &mut RenderedChardata,
    spec: &Spec<'_>,
    arg: &Term,
    control: char,
    prefix: &str,
    lowercase: bool,
) -> Result<(), IoLibError> {
    let base = base_from_precision(spec.precision, control)?;
    let mut digits = render_integer_radix(arg, base, lowercase, control)?;
    insert_integer_prefix(&mut digits, prefix);
    push_term_field_no_precision(out, &digits, spec)?;
    Ok(())
}

fn insert_base_prefix(digits: &mut String, base: u32) {
    let mut bytes = [0_u8; 3];
    let prefix = if base >= 10 {
        bytes[0] = b'0' + (base / 10) as u8;
        bytes[1] = b'0' + (base % 10) as u8;
        bytes[2] = b'#';
        &bytes[..3]
    } else {
        bytes[0] = b'0' + base as u8;
        bytes[1] = b'#';
        &bytes[..2]
    };
    insert_integer_prefix(
        digits,
        std::str::from_utf8(prefix).expect("base prefix is ASCII"),
    );
}

fn insert_integer_prefix(digits: &mut String, prefix: &str) {
    let sign_len = usize::from(digits.starts_with('-'));
    digits.reserve(prefix.len());
    digits.insert_str(sign_len, prefix);
}

fn base_from_precision(precision: Option<i32>, control: char) -> Result<u32, IoLibError> {
    let base = precision.unwrap_or(10);
    if !(2..=36).contains(&base) {
        return Err(IoLibError::BadPrecision {
            control,
            value: i64::from(base),
            expected: "base in 2..=36",
        });
    }
    Ok(base as u32)
}

/// `erlang:integer_to_list(Int, Base)` with optional lowercasing.
fn render_radix(n: i64, base: u32, lowercase: bool) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let negative = n < 0;
    let mut v = (n as i128).unsigned_abs();
    let mut buf = Vec::new();
    while v > 0 {
        let digit = (v % u128::from(base)) as u32;
        let ch = std::char::from_digit(digit, base).unwrap();
        // `char::from_digit` yields lowercase digits; raise them unless the
        // lowercase variant was requested, matching `integer_to_list/2`'s
        // uppercase output (OTP lowercases afterwards via `cond_lowercase`).
        buf.push(if lowercase {
            ch
        } else {
            ch.to_ascii_uppercase()
        });
        v /= u128::from(base);
    }
    if negative {
        buf.push('-');
    }
    buf.iter().rev().collect()
}

fn render_integer_radix(
    integer: &Term,
    base: u32,
    lowercase: bool,
    control: char,
) -> Result<String, IoLibError> {
    match integer {
        Term::SmallInteger(value) => Ok(render_radix(i64::from(*value), base, lowercase)),
        Term::Integer(value) => Ok(render_radix(i64::from(*value), base, lowercase)),
        Term::BigInt(value) => Ok(render_bigint_radix(value, base, lowercase)),
        _ => Err(IoLibError::wrong_type(control, "an integer", integer)),
    }
}

/// Render an ETF arbitrary-precision integer without narrowing its value.
///
/// ETF stores the magnitude in little-endian base 256. Repeated in-place
/// division converts that magnitude to OTP's requested base while retaining
/// the wire sign (except that either signed representation of zero renders as
/// `0`).
fn render_bigint_radix(value: &crate::BigInt, base: u32, lowercase: bool) -> String {
    let mut magnitude = value.digits.clone();
    while magnitude.last() == Some(&0) {
        magnitude.pop();
    }
    if magnitude.is_empty() {
        return "0".to_string();
    }

    let mut rendered = Vec::new();
    while !magnitude.is_empty() {
        let mut remainder = 0_u32;
        for digit in magnitude.iter_mut().rev() {
            let dividend = (remainder << 8) | u32::from(*digit);
            *digit = (dividend / base) as u8;
            remainder = dividend % base;
        }
        let digit = char::from_digit(remainder, base).expect("base and remainder are valid");
        rendered.push(if lowercase {
            digit
        } else {
            digit.to_ascii_uppercase()
        });
        while magnitude.last() == Some(&0) {
            magnitude.pop();
        }
    }
    if value.sign == crate::Sign::Negative {
        rendered.push('-');
    }
    rendered.iter().rev().collect()
}

fn prefix_arg_to_string(arg: &Term, control: char) -> Result<String, IoLibError> {
    match arg {
        Term::Atom(a) => Ok(a.as_str().to_string()),
        // OTP's `control_small` accepts atoms or prefixes passing
        // `true = io_lib:deep_char_list(Prefix)` (io_lib.erl:1303-1317):
        // integers in the Unicode scalar range, nested lists, nil
        // tails -- no binaries, no surrogates, no values past
        // 0x10FFFF. Anything else crashes OTP's guard, so every
        // non-conformant prefix is a typed rejection here before the
        // chardata walker (which alone accepts iolist binaries) runs.
        Term::List { .. } | Term::Nil => {
            if !is_deep_char_list(arg) {
                return Err(IoLibError::wrong_type(
                    control,
                    "an atom or character-list prefix",
                    arg,
                ));
            }
            string_arg(arg, true).map_err(|e| match e {
                IoLibError::WrongArgumentType { got, .. } => IoLibError::WrongArgumentType {
                    control,
                    expected: "an atom or character-list prefix",
                    got,
                },
                other => other,
            })
        }
        _ => Err(IoLibError::wrong_type(
            control,
            "an atom or character-list prefix",
            arg,
        )),
    }
}

/// One pending list in [`is_deep_char_list`]'s walk.
struct DeepListFrame<'a> {
    elements: &'a [Term],
    next: usize,
    tail: &'a Term,
}

/// OTP `io_lib:deep_char_list/1` (io_lib.erl:1303-1317): a possibly deep
/// list of integer codepoints in the Unicode scalar range (surrogates
/// and the noncharacters 0xFFFE/0xFFFF excluded), nested lists allowed,
/// binaries rejected, improper tails rejected. Walks iteratively so a
/// deep prefix needs no Rust call-stack depth.
fn is_deep_char_list(term: &Term) -> bool {
    let scalar = |cp: u32| {
        cp < 0xD800
            || ((0xDFFF + 1)..0xFFFE).contains(&cp)
            || ((0xFFFF + 1)..=0x10FFFF).contains(&cp)
    };
    let codepoint = |item: &Term| -> Option<u32> {
        match item {
            // OTP's guard is `is_integer(C)` plus the range, so a
            // non-minimal bignum carrying an in-range value qualifies like
            // the same value in `Term::Integer` position.
            Term::SmallInteger(v) => Some(u32::from(*v)),
            Term::Integer(v) => u32::try_from(*v).ok(),
            Term::BigInt(_) => bigint_to_i64(item).and_then(|v| u32::try_from(v).ok()),
            _ => None,
        }
    };
    let mut frames: Vec<DeepListFrame<'_>> = Vec::new();
    let mut current = term;
    loop {
        match current {
            Term::Nil => {}
            Term::List { elements, tail } => {
                if let Some(first) = elements.first() {
                    frames.push(DeepListFrame {
                        elements,
                        next: 1,
                        tail,
                    });
                    current = first;
                    continue;
                }
                // An empty element run continues through the tail, which
                // must itself be a list or `[]`; the walk resumes at the
                // top so the tail's own elements are still visited.
                match tail.as_ref() {
                    Term::Nil => {}
                    t @ Term::List { .. } => {
                        current = t;
                        continue;
                    }
                    _ => return false,
                }
            }
            item => match codepoint(item) {
                Some(cp) if scalar(cp) => {}
                _ => return false,
            },
        }
        // Advance to the innermost frame's next element; when it runs out,
        // continue through the frame's list tail.
        loop {
            let Some(frame) = frames.last_mut() else {
                return true;
            };
            if let Some(next) = frame.elements.get(frame.next) {
                frame.next += 1;
                current = next;
                break;
            }
            let frame = frames.pop().expect("checked non-empty above");
            match frame.tail {
                Term::Nil => {}
                t @ Term::List { .. } => {
                    current = t;
                    break;
                }
                _ => return false,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Field formatting (term/string/char/float padding + adjust)
// ---------------------------------------------------------------------------

/// `io_lib_format:term/6`: pad/truncate a pre-rendered term to the field.
fn push_term_field(out: &mut RenderedChardata, s: &str, spec: &Spec<'_>) -> Result<(), IoLibError> {
    if spec.width.is_none() && spec.precision.is_none() {
        out.push_str(s);
        return Ok(());
    }
    let len = field_text_length(s, spec.control)?;
    match (spec.width, spec.precision) {
        (None, None) => unreachable!("handled before length calculation"),
        (None, Some(p)) => push_term_pad(out, s, len, p, p, spec)?,
        (Some(f), p0) => {
            let p = match p0 {
                None => f,
                Some(pp) => pp.min(f),
            }
            .min(len);
            push_term_pad(out, s, len, f, p, spec)?;
        }
    }
    Ok(())
}

/// Integer directives (`~b`/`~B`/`~x`/`~X`/`~#`/`~+`) consume the precision
/// as the radix, so OTP's `unprefixed_integer`/`prefixed_integer` pass
/// precision `none` to `term`. Only the field width pads.
fn push_term_field_no_precision(
    out: &mut RenderedChardata,
    s: &str,
    spec: &Spec<'_>,
) -> Result<(), IoLibError> {
    if spec.width.is_none() {
        out.push_str(s);
        return Ok(());
    }
    let len = field_text_length(s, spec.control)?;
    match spec.width {
        None => unreachable!("handled before length calculation"),
        Some(f) => {
            let p = f.min(len);
            push_term_pad(out, s, len, f, p, spec)?;
        }
    }
    Ok(())
}

fn push_term_pad(
    out: &mut RenderedChardata,
    s: &str,
    len: i32,
    f: i32,
    p: i32,
    spec: &Spec<'_>,
) -> Result<(), IoLibError> {
    if len > p {
        // Overflow: the field keeps `chars($*, P)`, P `*` overflow-marker
        // characters, plus `F - P` pad characters around them per the adjust.
        let pad_count = checked_field_difference(f, p, spec.control)?;
        push_adjusted_repeated_char(out, '*', p, pad_count, &spec.pad, spec.adjust);
    } else {
        let pad_count = checked_field_difference(f, len, spec.control)?;
        push_adjusted_text(out, s, pad_count, &spec.pad, spec.adjust);
    }
    Ok(())
}

/// `io_lib_format:string/6`.
fn push_string_field(
    out: &mut RenderedChardata,
    s: &str,
    spec: &Spec<'_>,
) -> Result<(), IoLibError> {
    if spec.width.is_none() && spec.precision.is_none() {
        out.push_str(s);
        return Ok(());
    }
    let n = field_text_length(s, spec.control)?;
    match (spec.width, spec.precision) {
        (None, None) => unreachable!("handled before length calculation"),
        (Some(f), None) => {
            push_string_field_pad(out, s, f, n, &spec.pad, spec.adjust, spec.control)?
        }
        (None, Some(p)) => {
            push_string_field_pad(out, s, p, n, &spec.pad, Adjust::Left, spec.control)?
        }
        (Some(f), Some(p)) if f >= p => {
            if f > p {
                let outer_pad = checked_field_difference(f, p, spec.control)?;
                if n > p {
                    push_adjusted_text(out, truncate(s, p), outer_pad, &spec.pad, spec.adjust);
                } else if n < p {
                    if spec.adjust == Adjust::Right {
                        push_padding(out, &spec.pad, outer_pad);
                    }
                    out.push_str(s);
                    push_padding(
                        out,
                        &spec.pad,
                        checked_field_difference(p, n, spec.control)?,
                    );
                    if spec.adjust == Adjust::Left {
                        push_padding(out, &spec.pad, outer_pad);
                    }
                } else {
                    push_adjusted_text(out, s, outer_pad, &spec.pad, spec.adjust);
                }
            } else {
                push_string_field_pad(out, s, f, n, &spec.pad, spec.adjust, spec.control)?;
            }
        }
        (Some(width), Some(precision)) => {
            return Err(IoLibError::FieldWidthBelowPrecision {
                control: spec.control,
                width,
                precision,
            });
        }
    }
    Ok(())
}

fn push_string_field_pad(
    out: &mut RenderedChardata,
    s: &str,
    f: i32,
    n: i32,
    pad: &Term,
    adjust: Adjust,
    control: char,
) -> Result<(), IoLibError> {
    if n > f {
        out.push_str(truncate(s, f));
    } else if n < f {
        push_adjusted_text(
            out,
            s,
            checked_field_difference(f, n, control)?,
            pad,
            adjust,
        );
    } else {
        out.push_str(s);
    }
    Ok(())
}

/// The first `n` characters of `s` (the whole string when it is shorter).
fn truncate(s: &str, n: i32) -> &str {
    let count = n.max(0) as usize;
    match s.char_indices().nth(count) {
        Some((end, _)) => &s[..end],
        None => s,
    }
}

/// `io_lib_format:char/5`.
fn push_char_field(out: &mut RenderedChardata, c: char, spec: &Spec<'_>) -> Result<(), IoLibError> {
    match (spec.width, spec.precision) {
        (None, None) => out.push_repeated_char(c, 1),
        (Some(f), None) => out.push_repeated_char(c, f),
        (None, Some(p)) => out.push_repeated_char(c, p),
        (Some(f), Some(p)) if f >= p => {
            push_adjusted_repeated_char(
                out,
                c,
                p,
                checked_field_difference(f, p, spec.control)?,
                &spec.pad,
                spec.adjust,
            );
        }
        (Some(width), Some(precision)) => {
            return Err(IoLibError::FieldWidthBelowPrecision {
                control: spec.control,
                width,
                precision,
            });
        }
    }
    Ok(())
}

/// `io_lib_format:newline/4`. The precision is ignored, as OTP ignores it;
/// a left adjustment has no clause at all.
fn push_newline_field(out: &mut RenderedChardata, spec: &Spec<'_>) -> Result<(), IoLibError> {
    match (spec.width, spec.adjust) {
        (None, _) => out.push_repeated_char('\n', 1),
        (Some(f), Adjust::Right) => {
            out.push_repeated_char('\n', f);
        }
        (Some(_), Adjust::Left) => return Err(IoLibError::LeftAdjustedNewline),
    }
    Ok(())
}

/// Float fields that overflow their width retain only marker characters.
fn push_fixed_float_field(
    out: &mut RenderedChardata,
    value: f64,
    precision: i32,
    render: fn(f64, i32) -> String,
    spec: &Spec<'_>,
) -> Result<(), IoLibError> {
    // The digit source contains 21 digits. Even the smallest subnormal
    // needs fewer than 350 decimal places to reach the end of those digits.
    // Above this precision, every additional place contributes one zero,
    // with the sign, exponent, rounding and ~g mode already settled.
    let measured_precision = precision.min(350);
    let mut body = render(value, measured_precision);
    let extra_zeros = (precision - measured_precision) as usize;
    let units = body.len() + extra_zeros;
    if let Some(width) = spec.width
        && units > width as usize
    {
        out.push_repeated_char('*', width);
        return Ok(());
    }
    if !out.fits_budget(units) {
        return Ok(());
    }
    if extra_zeros != 0 {
        body = render(value, precision);
    }
    push_term_field_no_precision(out, &body, spec)
}

fn field_text_length(text: &str, control: char) -> Result<i32, IoLibError> {
    i32::try_from(text.chars().count()).map_err(|_| IoLibError::FieldValueOverflow {
        control,
        value: i64::from(i32::MAX) + 1,
    })
}

fn checked_field_difference(left: i32, right: i32, control: char) -> Result<i32, IoLibError> {
    let value = left
        .checked_sub(right)
        .ok_or(IoLibError::FieldValueOverflow {
            control,
            value: i64::from(left) - i64::from(right),
        })?;
    Ok(value)
}

fn push_adjusted_text(
    out: &mut RenderedChardata,
    data: &str,
    pad_count: i32,
    pad: &Term,
    adjust: Adjust,
) {
    match adjust {
        Adjust::Left => {
            out.push_str(data);
            push_padding(out, pad, pad_count);
        }
        Adjust::Right => {
            push_padding(out, pad, pad_count);
            out.push_str(data);
        }
    }
}

fn push_adjusted_repeated_char(
    out: &mut RenderedChardata,
    data: char,
    data_count: i32,
    pad_count: i32,
    pad: &Term,
    adjust: Adjust,
) {
    match adjust {
        Adjust::Left => {
            out.push_repeated_char(data, data_count);
            push_padding(out, pad, pad_count);
        }
        Adjust::Right => {
            push_padding(out, pad, pad_count);
            out.push_repeated_char(data, data_count);
        }
    }
}

fn push_padding(out: &mut RenderedChardata, pad: &Term, count: i32) {
    if count <= 0 {
        return;
    }
    if let Some(character) = integer_scalar(pad) {
        out.push_repeated_char(character, count);
    } else {
        out.push_repeated_term(pad, count);
    }
}

// ---------------------------------------------------------------------------
// Argument extraction + type checks
// ---------------------------------------------------------------------------

fn take_arg<'a>(
    args: &'a [Term],
    arg_idx: &mut usize,
    control: char,
) -> Result<&'a Term, IoLibError> {
    if *arg_idx >= args.len() {
        return Err(IoLibError::NotEnoughArguments {
            control,
            supplied: args.len(),
        });
    }
    let a = &args[*arg_idx];
    *arg_idx += 1;
    Ok(a)
}

/// Extract a bounded integer control value (the dynamic `*` field value,
/// or a `~W`/`~P` depth). Data integers for `~c` and radix directives must
/// not use this narrowing path; the pad character stays a `Term` and is
/// handled at the padding site.
fn int_arg(arg: &Term, control: char) -> Result<i64, IoLibError> {
    match arg {
        Term::SmallInteger(v) => Ok(i64::from(*v)),
        Term::Integer(v) => Ok(i64::from(*v)),
        Term::BigInt(_) => bigint_to_i64(arg)
            .ok_or_else(|| IoLibError::wrong_type(control, "an integer that fits in i64", arg)),
        _ => {
            if control == '*' || control == '.' {
                Err(IoLibError::BadModifierArgument {
                    got: crate::describe_term(arg),
                })
            } else {
                Err(IoLibError::wrong_type(control, "an integer", arg))
            }
        }
    }
}

/// OTP's plain `~c` applies `band 255` to an arbitrary-size integer.
fn integer_latin1_byte(arg: &Term, control: char) -> Result<u8, IoLibError> {
    match arg {
        Term::SmallInteger(value) => Ok(*value),
        Term::Integer(value) => Ok((value & 0xFF) as u8),
        Term::BigInt(value) => {
            let low = value.digits.first().copied().unwrap_or(0);
            Ok(match value.sign {
                crate::Sign::Positive => low,
                crate::Sign::Negative => low.wrapping_neg(),
            })
        }
        _ => Err(IoLibError::wrong_type(control, "an integer", arg)),
    }
}

fn bigint_to_i64(arg: &Term) -> Option<i64> {
    let Term::BigInt(b) = arg else { return None };
    let significant = b
        .digits
        .iter()
        .rposition(|digit| *digit != 0)
        .map_or(&[][..], |last| &b.digits[..=last]);
    if significant.len() > 8 {
        return None;
    }
    let magnitude = significant
        .iter()
        .rev()
        .fold(0_u64, |value, digit| (value << 8) | u64::from(*digit));
    match b.sign {
        crate::Sign::Positive => i64::try_from(magnitude).ok(),
        crate::Sign::Negative if magnitude == 1_u64 << 63 => Some(i64::MIN),
        crate::Sign::Negative => i64::try_from(magnitude).ok().map(|value| -value),
    }
}

fn float_arg(arg: &Term, control: char) -> Result<f64, IoLibError> {
    match arg {
        Term::Float(f) => Ok(f.value()),
        _ => Err(IoLibError::wrong_type(control, "a float", arg)),
    }
}

/// `~s` argument: an atom, a character list (codepoints), or a binary.
///
/// `unicode` is the `t` modifier. It selects OTP's two routing functions:
/// plain `~s` (latin1) goes through `iolist_to_chars`, whose binary branch
/// is `binary_to_list` (each byte becomes one char); `~ts` (unicode) goes
/// through `cdata_to_chars`, whose binary branch is
/// `unicode:characters_to_list` (UTF-8 decode) with a `binary_to_list`
/// fallback when the bytes are not valid UTF-8.
/// (`io_lib_format.erl`: `control_limited($s, ...)`, `iolist_to_chars/1`,
/// `cdata_to_chars/1`.)
fn string_arg(arg: &Term, unicode: bool) -> Result<String, IoLibError> {
    match arg {
        Term::Atom(a) => Ok(a.as_str().to_string()),
        Term::Nil => Ok(String::new()),
        Term::Binary(bytes) => Ok(decode_string_binary(bytes, unicode)),
        Term::List { .. } => charlist_to_string(arg, unicode),
        _ => Err(IoLibError::wrong_type('s', "a string (chardata)", arg)),
    }
}

/// Decode a binary argument to `~s`/`~ts` and append it to `out`.
///
/// Latin1 (plain `~s`): each byte becomes one char (`binary_to_list`).
/// Unicode (`~ts`): UTF-8 decode, falling back to the latin1 byte mapping
/// when the bytes are not valid UTF-8, mirroring OTP's `cdata_to_chars`
/// binary branch, which catches a failed `unicode:characters_to_list` and
/// falls back to `binary_to_list`.
fn push_string_binary(bytes: &[u8], unicode: bool, out: &mut String) {
    if unicode {
        match std::str::from_utf8(bytes) {
            Ok(s) => out.push_str(s),
            Err(_) => out.extend(bytes.iter().map(|&b| b as char)),
        }
    } else {
        out.extend(bytes.iter().map(|&b| b as char));
    }
}

/// Decode a binary argument to `~s`/`~ts` into an owned String.
fn decode_string_binary(bytes: &[u8], unicode: bool) -> String {
    let mut s = String::new();
    push_string_binary(bytes, unicode, &mut s);
    s
}

/// Flatten an Erlang chardata list to a String. Elements are codepoint
/// integers, nested char lists, or binaries (iolist).
fn charlist_to_string(term: &Term, unicode: bool) -> Result<String, IoLibError> {
    let mut out = String::new();
    flatten_chardata(term, &mut out, unicode)?;
    Ok(out)
}

/// A partially-walked list, parked on [`flatten_chardata`]'s heap frame stack
/// while one of its children is flattened. `next` indexes `elements`; when it
/// runs off the end the tail is the frame's last child.
struct ListCursor<'a> {
    elements: &'a [Term],
    tail: &'a Term,
    next: usize,
}

/// Flatten chardata into `out`, walking nested lists through an explicit heap
/// frame stack.
///
/// This used to recurse, capped at 256 levels with a `ChardataDepthExceeded`
/// error. Nested `io_lib:format` calls produce ordinarily deep iolists --
/// each nesting level of the caller adds one to the result -- and OTP's
/// `iolist_to_chars` / `cdata_to_chars` impose no depth limit at all, so the
/// cap rejected input OTP accepts (resilience discipline, `CONTRIBUTING.md`:
/// input depth uses heap worklists too).
///
/// Improper tails do not consume a frame: a list's tail is visited after its
/// frame is popped, so a right-nested `[1|[2|[3|...]]]` chain walks in
/// constant frame-stack space.
///
/// A tail may only be a list, `[]`, or a binary. OTP's `iolist_to_chars/1`
/// and `cdata_to_chars/1` have no clause for a code point in tail position,
/// so `io_lib:format("~ts", [[$a | $b]])` is `badarg`.
fn flatten_chardata(term: &Term, out: &mut String, unicode: bool) -> Result<(), IoLibError> {
    let mut frames: Vec<ListCursor<'_>> = Vec::new();
    let mut current = term;

    loop {
        if let Some(cursor) = flatten_chardata_one(current, out, unicode)? {
            frames.push(cursor);
        }
        let Some(frame) = frames.last_mut() else {
            return Ok(());
        };
        match frame.elements.get(frame.next) {
            Some(element) => {
                frame.next += 1;
                current = element;
            }
            None => {
                current = frame.tail;
                frames.pop();
                if !matches!(current, Term::List { .. } | Term::Nil | Term::Binary(_)) {
                    return Err(IoLibError::wrong_type('s', "a string (chardata)", current));
                }
            }
        }
    }
}

/// Flatten one chardata item. Leaves append to `out` and return `None`; a
/// list returns the cursor its children are walked through.
fn flatten_chardata_one<'a>(
    term: &'a Term,
    out: &mut String,
    unicode: bool,
) -> Result<Option<ListCursor<'a>>, IoLibError> {
    if let Term::List { elements, tail } = term {
        return Ok(Some(ListCursor {
            elements,
            tail: tail.as_ref(),
            next: 0,
        }));
    }
    flatten_chardata_leaf(term, out, unicode)?;
    Ok(None)
}

/// Gate and append one integer chardata codepoint, applying OTP's value
/// gates: latin1 `~s` accepts `0..=255` (`iolist_to_chars/1`,
/// io_lib_format.erl:789-793), unicode `~ts` accepts any non-negative
/// integer OTP's `cdata_to_chars/1` keeps, which for this crate's
/// `String` output is the Unicode scalar values (`char::from_u32`).
fn push_chardata_codepoint(
    cp: u32,
    term: &Term,
    unicode: bool,
    out: &mut String,
) -> Result<(), IoLibError> {
    if !unicode && cp > 255 {
        return Err(IoLibError::wrong_type(
            's',
            "a latin1 codepoint (0..=255)",
            term,
        ));
    }
    char::from_u32(cp)
        .map(|ch| out.push(ch))
        .ok_or_else(|| IoLibError::wrong_type('s', "a valid codepoint integer", term))
}

/// Append one non-list chardata item to `out`.
fn flatten_chardata_leaf(term: &Term, out: &mut String, unicode: bool) -> Result<(), IoLibError> {
    match term {
        Term::Nil => Ok(()),
        // A `u8` is always a valid Unicode scalar value; the wider
        // integer arms below carry the real validity checks.
        Term::SmallInteger(v) => {
            out.push(*v as char);
            Ok(())
        }
        Term::Integer(v) if *v >= 0 => push_chardata_codepoint(
            u32::try_from(*v).expect("non-negative i32 fits u32"),
            term,
            unicode,
            out,
        ),
        // OTP's chardata gates are on the integer VALUE, not the wire
        // representation: `iolist_to_chars([C|Cs]) when is_integer(C), C
        // >= 0, C =< 255` (io_lib_format.erl:789) and `cdata_to_chars`'s
        // bare `is_integer(C)`. The erly decoder never normalises a
        // SMALL_BIG/LARGE_BIG down to Integer, so a non-minimal bignum
        // carrying a byte value arrives here as a BigInt and must format
        // exactly like the same value in the Integer arm.
        Term::BigInt(_) => {
            match bigint_to_i64(term)
                .filter(|v| *v >= 0)
                .and_then(|v| u32::try_from(v).ok())
            {
                Some(cp) => push_chardata_codepoint(cp, term, unicode, out),
                // Beyond i64/u32: OTP keeps such a bignum as a chardata
                // integer for `~ts`; this crate's String output cannot
                // hold it, and every such value also fails the latin1
                // value gate.
                None => Err(IoLibError::wrong_type(
                    's',
                    if unicode {
                        "a valid codepoint integer"
                    } else {
                        "a latin1 codepoint (0..=255)"
                    },
                    term,
                )),
            }
        }
        Term::Binary(bytes) => {
            push_string_binary(bytes, unicode, out);
            Ok(())
        }
        // `Term::List` is handled by the caller, which walks it through a
        // heap frame rather than descending here.
        _ => Err(IoLibError::wrong_type('s', "a string (chardata)", term)),
    }
}

/// Decode the next UTF-8 char at byte offset `i` (which is on a char
/// boundary because the caller advances by `len_utf8()`).
fn next_char(s: &str, i: usize) -> char {
    s[i..].chars().next().expect("offset is within bounds")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_pad_is_borrowed_even_when_ignored() {
        let args = [Term::Binary(vec![0; 4096])];
        let mut index = 0;
        let (spec, _) = collect_cseq("~..*i", 1, &args, &mut index, 0).unwrap();
        assert_eq!(index, 1);
        assert!(std::ptr::eq(spec.pad.as_ref(), &args[0]));
    }

    fn list(elements: Vec<Term>, tail: Term) -> Term {
        Term::List {
            elements,
            tail: Box::new(tail),
        }
    }

    #[test]
    fn string_directives_accept_only_chardata_tails() {
        // `io_lib:format("~ts", [[$a, $b | $c]])` is `badarg` on the pinned
        // OTP; a binary tail is chardata and formats.
        let code_point_tail = list(
            vec![Term::SmallInteger(b'a'), Term::SmallInteger(b'b')],
            Term::SmallInteger(b'c'),
        );
        for directive in ["~s", "~ts"] {
            assert!(
                format(directive, std::slice::from_ref(&code_point_tail)).is_err(),
                "{directive}"
            );
        }
        let binary_tail = list(vec![Term::SmallInteger(b'a')], Term::Binary(b"b".to_vec()));
        assert_eq!(format("~ts", &[binary_tail]).unwrap(), "ab");
    }

    #[test]
    fn radix_prefixes_require_otp_deep_char_lists() {
        // `~x`/`~X` gate their prefix through `true =
        // io_lib:deep_char_list(Prefix)` (probed on OTP 29.1.2: nested
        // binaries, surrogates, values past 0x10FFFF, and improper tails
        // all crash; nested lists of Unicode scalars format).
        let good = list(
            vec![Term::SmallInteger(b'.'), Term::Integer(0x1F600)],
            Term::Nil,
        );
        assert_eq!(
            format("~x", &[Term::SmallInteger(255), good]).unwrap(),
            ".\u{1F600}255"
        );

        let with_binary = list(vec![Term::SmallInteger(b'.')], Term::Binary(b"ab".to_vec()));
        assert!(format("~x", &[Term::SmallInteger(255), with_binary]).is_err());

        let with_surrogate = list(
            vec![Term::SmallInteger(b'.'), Term::Integer(0xD800)],
            Term::Nil,
        );
        assert!(format("~x", &[Term::SmallInteger(255), with_surrogate]).is_err());

        let with_noncharacter = list(
            vec![Term::SmallInteger(b'.'), Term::Integer(0xFFFE)],
            Term::Nil,
        );
        assert!(format("~x", &[Term::SmallInteger(255), with_noncharacter]).is_err());

        let improper = list(
            vec![Term::SmallInteger(b'.'), Term::SmallInteger(b'a')],
            Term::SmallInteger(b'b'),
        );
        assert!(format("~x", &[Term::SmallInteger(255), improper]).is_err());
    }

    #[test]
    fn string_directives_gate_bigint_by_value_like_otp() {
        // OTP's latin1 `~s` gate is on the integer value (`iolist_to_chars`
        // accepts `C >= 0, C =< 255`, io_lib_format.erl:789), not the ETF
        // representation: a non-minimal SMALL_BIG carrying 200 decodes as
        // a BigInt and formats like the same value inside a charlist. A
        // top-level integer argument has no `iolist_to_chars` clause and
        // stays rejected, exactly like OTP.
        let byte_value = Term::BigInt(crate::BigInt {
            sign: crate::Sign::Positive,
            digits: vec![200],
        });
        let nested = list(vec![byte_value.clone()], Term::Nil);
        assert_eq!(
            format("~s", std::slice::from_ref(&nested)).unwrap(),
            "\u{c8}"
        );
        assert_eq!(
            format("~ts", std::slice::from_ref(&nested)).unwrap(),
            "\u{c8}"
        );
        assert!(format("~s", std::slice::from_ref(&byte_value)).is_err());
        // Values above the latin1 byte range stay rejected in `~s`.
        let above = list(
            vec![Term::BigInt(crate::BigInt {
                sign: crate::Sign::Positive,
                digits: vec![0, 1],
            })],
            Term::Nil,
        );
        assert!(format("~s", &[above]).is_err());
    }
}
