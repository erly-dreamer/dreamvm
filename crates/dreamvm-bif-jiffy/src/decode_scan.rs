//! Jiffy-faithful decode-error locator.
//!
//! `serde_json` parses the happy path (values, bignums, UTF-8, options), but its
//! error type collapses jiffy's decode-fault taxonomy: every malformed token
//! surfaces as one opaque error whose column does not line up with jiffy's byte
//! offset. jiffy (`c_src/decoder.c`) instead reports one of `invalid_literal` /
//! `invalid_string` / `invalid_number` / `invalid_json` / `truncated_json` /
//! `invalid_trailing_data`, each at a precise 1-based byte position.
//!
//! To match jiffy byte-for-byte on the *error* path, [`classify`] re-walks the
//! input with a direct port of jiffy's decoder state machine and number/string
//! sub-scanners, and returns the first fault's `{Pos, Atom}` reason. This runs
//! only when serde has already rejected the input (a cold path), so the port
//! costs nothing on a successful decode.
//!
//! Every position and atom below is pinned against the real jiffy 2.0.1 NIF by
//! the differential test in `tests/oracle.rs` (`jiffy_decode_error_atoms`).
//!
//! ## Fidelity note
//!
//! The port mirrors `decoder.c`'s stack machine: an initial `st_value`, and
//! `st_object` / `st_array` container frames interleaved with `st_key` /
//! `st_colon` / `st_comma` / `st_done` expectation frames. Container `[` / `{`
//! push their frames *on top of* the pending `st_value` (jiffy never pops it
//! until the container closes), so a close pops the buried value too. The one
//! datum jiffy reads from its half-built term -- "is the current container still
//! empty?" -- is tracked here as a `fresh` flag on the value/key frame (set when
//! pushed by a bracket, cleared when pushed by a comma).

use dreamvm_error::Exception;

use crate::jiffy_error;

/// Result of scanning a single string or number token.
enum Scan {
    /// The token is well-formed; `usize` is the 0-based index one past its end.
    Valid(usize),
    /// The token is malformed; `usize` is the 0-based offending byte index
    /// (jiffy reports `index + 1`).
    Invalid(usize),
}

/// A decoder expectation / container frame (jiffy's `st_*` stack entries).
#[derive(Clone, Copy)]
enum St {
    /// Expecting a JSON value. `fresh` is true when this slot is the first
    /// element of its container (an immediately-following `]` closes an empty
    /// array); false once a comma has advanced past at least one element.
    Value { fresh: bool },
    /// Expecting an object key (or a `}` closing an empty / just-comma object).
    Key { fresh: bool },
    /// Expecting the `:` between an object key and its value.
    Colon,
    /// Expecting a `,` or the closing `]` / `}` after a completed element.
    Comma,
    /// A container marker sitting under its expectation frames.
    Object,
    /// A container marker sitting under its expectation frames.
    Array,
    /// The single top-level value has been parsed; only trailing whitespace or
    /// a trailer may follow.
    Done,
}

/// Classify a decode failure the way jiffy's `decoder.c` would, returning the
/// exact `{Pos, Atom}` reason.
///
/// Called only after `serde_json` has itself rejected `bytes`. Returns `None`
/// only if the port walks the whole input without finding a fault (jiffy would
/// accept it) -- a serde-stricter-than-jiffy edge the caller resolves with its
/// own fallback.
pub fn classify(bytes: &[u8]) -> Option<Exception> {
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<St> = vec![St::Value { fresh: true }];

    while i < len {
        // `dec_curr`: the top-of-stack expectation drives this byte.
        let top = *stack.last()?;
        match top {
            St::Value { fresh } => {
                match bytes[i] {
                    b' ' | b'\n' | b'\r' | b'\t' => i = skip_whitespace(bytes, i + 1),
                    b'n' => {
                        if i + 3 >= len || &bytes[i..i + 4] != b"null" {
                            return Some(jiffy_error::invalid_literal((i + 1) as i64));
                        }
                        stack.pop();
                        i += 4;
                        complete(&mut stack);
                    }
                    b't' => {
                        if i + 3 >= len || &bytes[i..i + 4] != b"true" {
                            return Some(jiffy_error::invalid_literal((i + 1) as i64));
                        }
                        stack.pop();
                        i += 4;
                        complete(&mut stack);
                    }
                    b'f' => {
                        if i + 4 >= len || &bytes[i..i + 5] != b"false" {
                            return Some(jiffy_error::invalid_literal((i + 1) as i64));
                        }
                        stack.pop();
                        i += 5;
                        complete(&mut stack);
                    }
                    b'"' => match scan_string(bytes, i) {
                        Scan::Invalid(at) => {
                            return Some(jiffy_error::invalid_string_decode((at + 1) as i64));
                        }
                        Scan::Valid(end) => {
                            i = end;
                            stack.pop();
                            complete(&mut stack);
                        }
                    },
                    b'-' | b'0'..=b'9' => match scan_number(bytes, i) {
                        Scan::Invalid(at) => {
                            return Some(jiffy_error::invalid_number((at + 1) as i64));
                        }
                        Scan::Valid(end) => {
                            i = end;
                            stack.pop();
                            complete(&mut stack);
                        }
                    },
                    b'{' => {
                        // Push the object + key frames ON TOP of this value.
                        stack.push(St::Object);
                        stack.push(St::Key { fresh: true });
                        i += 1;
                    }
                    b'[' => {
                        stack.push(St::Array);
                        stack.push(St::Value { fresh: true });
                        i += 1;
                    }
                    b']' => {
                        if !fresh {
                            return Some(jiffy_error::invalid_json((i + 1) as i64));
                        }
                        stack.pop(); // the fresh Value
                        if !matches!(stack.pop(), Some(St::Array)) {
                            return Some(jiffy_error::invalid_json((i + 1) as i64));
                        }
                        stack.pop(); // the buried Value
                        i += 1;
                        complete(&mut stack);
                    }
                    _ => return Some(jiffy_error::invalid_json((i + 1) as i64)),
                }
            }
            St::Key { fresh } => match bytes[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i = skip_whitespace(bytes, i + 1),
                b'"' => match scan_string(bytes, i) {
                    Scan::Invalid(at) => {
                        return Some(jiffy_error::invalid_string_decode((at + 1) as i64));
                    }
                    Scan::Valid(end) => {
                        i = end;
                        stack.pop();
                        stack.push(St::Colon);
                    }
                },
                b'}' => {
                    if !fresh {
                        return Some(jiffy_error::invalid_json((i + 1) as i64));
                    }
                    stack.pop(); // Key
                    stack.pop(); // Object
                    stack.pop(); // buried Value
                    i += 1;
                    complete(&mut stack);
                }
                _ => return Some(jiffy_error::invalid_json((i + 1) as i64)),
            },
            St::Colon => match bytes[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i = skip_whitespace(bytes, i + 1),
                b':' => {
                    stack.pop();
                    stack.push(St::Value { fresh: false });
                    i += 1;
                }
                _ => return Some(jiffy_error::invalid_json((i + 1) as i64)),
            },
            St::Comma => match bytes[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i = skip_whitespace(bytes, i + 1),
                b',' => {
                    stack.pop();
                    match stack.last() {
                        Some(St::Object) => stack.push(St::Key { fresh: false }),
                        Some(St::Array) => stack.push(St::Value { fresh: false }),
                        // `internal_error` in jiffy: unreachable by construction.
                        _ => return None,
                    }
                    i += 1;
                }
                b'}' => {
                    stack.pop(); // Comma
                    if !matches!(stack.pop(), Some(St::Object)) {
                        return Some(jiffy_error::invalid_json((i + 1) as i64));
                    }
                    stack.pop(); // buried Value
                    i += 1;
                    complete(&mut stack);
                }
                b']' => {
                    stack.pop(); // Comma
                    if !matches!(stack.pop(), Some(St::Array)) {
                        return Some(jiffy_error::invalid_json((i + 1) as i64));
                    }
                    stack.pop(); // buried Value
                    i += 1;
                    complete(&mut stack);
                }
                _ => return Some(jiffy_error::invalid_json((i + 1) as i64)),
            },
            St::Done => match bytes[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i = skip_whitespace(bytes, i + 1),
                // A non-whitespace byte after the value ends the parse loop;
                // it is handled as a trailer below.
                _ => break,
            },
            // Container markers are never the live top-of-stack.
            St::Object | St::Array => return None,
        }
    }

    // `decode_done`: mirror decoder.c's tail. A non-whitespace trailer is
    // invalid_trailing_data; otherwise a stack that has not reached `st_done`
    // means the input ran out mid-term (truncated_json).
    if i < len {
        return Some(jiffy_error::invalid_trailing_data((i + 1) as i64));
    }
    if matches!(stack.last(), Some(St::Done)) {
        // A complete, clean parse: serde rejected something jiffy accepts.
        None
    } else {
        Some(jiffy_error::truncated_json((i + 1) as i64))
    }
}

/// jiffy's post-value bookkeeping (`decoder.c` lines after each value): mark the
/// parse done at the top level, otherwise expect a comma before the next
/// element.
fn complete(stack: &mut Vec<St>) {
    match stack.last() {
        None => stack.push(St::Done),
        Some(St::Value { .. } | St::Key { .. }) => {
            // The value was the buried slot under a container that is still
            // being assembled; no comma frame is added here.
        }
        Some(_) => stack.push(St::Comma),
    }
}

/// `skip_whitespace`: advance past JSON insignificant whitespace.
fn skip_whitespace(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\n' | b'\r' | b'\t') {
        i += 1;
    }
    i
}

/// Port of `dec_string`: `bytes[start]` is the opening `"`. Returns the index
/// past the closing quote, or the offending byte index. Position semantics
/// (including the post-increment quirks in the surrogate path) match
/// `decoder.c` byte-for-byte.
fn scan_string(bytes: &[u8], start: usize) -> Scan {
    let len = bytes.len();
    let mut i = start + 1; // past the opening quote
    while i < len {
        let c = bytes[i];
        if c < 0x20 {
            return Scan::Invalid(i); // raw control byte
        } else if c == b'"' {
            return Scan::Valid(i + 1);
        } else if c == b'\\' {
            if i + 1 >= len {
                return Scan::Invalid(i); // lone trailing backslash
            }
            i += 1; // to the escape char
            match bytes[i] {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 1,
                b'u' => {
                    i += 1;
                    if i + 4 >= len {
                        return Scan::Invalid(i);
                    }
                    let hi = match hex4(&bytes[i..]) {
                        Some(h) => h,
                        None => return Scan::Invalid(i),
                    };
                    i += 4;
                    if (0xD800..0xDC00).contains(&hi) {
                        // High surrogate: must be followed by `\uXXXX` low half.
                        if i + 6 >= len {
                            return Scan::Invalid(i);
                        }
                        // decoder.c post-increments d->i across these two checks.
                        if bytes[i] != b'\\' {
                            return Scan::Invalid(i + 1);
                        }
                        i += 1;
                        if bytes[i] != b'u' {
                            return Scan::Invalid(i + 1);
                        }
                        i += 1;
                        match hex4(&bytes[i..]) {
                            // unicode_from_pair fails unless `lo` is a low
                            // surrogate; d->i is still at the low half.
                            Some(lo) if is_low_surrogate(lo) => {}
                            _ => return Scan::Invalid(i),
                        }
                        i += 4;
                    }
                }
                _ => return Scan::Invalid(i), // unknown escape
            }
        } else if c < 0x80 {
            i += 1; // plain ASCII body byte
        } else {
            match utf8_len(&bytes[i..]) {
                Some(n) => i += n,
                None => return Scan::Invalid(i), // invalid UTF-8
            }
        }
    }
    // Ran off the end without a closing quote.
    Scan::Invalid(i)
}

/// Port of the ffc JSON number grammar used by `dec_number`. `bytes[start]` is
/// `-` or a digit. Returns the index one past the number, or the offending
/// index. Notably a leading `0` immediately followed by another digit is
/// rejected *at the leading zero* (jiffy: `00` -> position 1).
fn scan_number(bytes: &[u8], start: usize) -> Scan {
    let len = bytes.len();
    let mut i = start;

    if bytes[i] == b'-' {
        i += 1;
        if i >= len || !bytes[i].is_ascii_digit() {
            return Scan::Invalid(i);
        }
    }

    // Integer part.
    if bytes[i] == b'0' {
        let zero = i;
        i += 1;
        if i < len && bytes[i].is_ascii_digit() {
            return Scan::Invalid(zero); // leading zero followed by a digit
        }
    } else {
        // bytes[i] is 1..=9 (guaranteed a digit here).
        i += 1;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }

    // Fraction.
    if i < len && bytes[i] == b'.' {
        i += 1;
        if i >= len || !bytes[i].is_ascii_digit() {
            return Scan::Invalid(i);
        }
        i += 1;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }

    // Exponent.
    if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        if i >= len || !bytes[i].is_ascii_digit() {
            return Scan::Invalid(i);
        }
        i += 1;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }

    Scan::Valid(i)
}

/// Parse exactly four hex digits into a code unit; `None` on a non-hex byte or a
/// slice shorter than four (mirrors `int_from_hex` returning negative).
fn hex4(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    let mut acc = 0u32;
    for &b in &bytes[..4] {
        let d = (b as char).to_digit(16)?;
        acc = acc * 16 + d;
    }
    Some(acc)
}

/// A `\u` code unit is a low surrogate iff it sits in `DC00..=DFFF` (mirrors
/// `unicode_from_pair` rejecting anything else after a high surrogate).
fn is_low_surrogate(lo: u32) -> bool {
    (0xDC00..=0xDFFF).contains(&lo)
}

/// Length of the UTF-8 sequence starting at `bytes[0]`, or `None` if that
/// leading scalar is not valid UTF-8 (mirrors `utf8_validate` returning 0). A
/// non-zero `valid_up_to()` proves the first scalar decoded cleanly.
fn utf8_len(bytes: &[u8]) -> Option<usize> {
    let prefix = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) if e.valid_up_to() > 0 => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("valid_up_to prefix is UTF-8")
        }
        Err(_) => return None,
    };
    prefix.chars().next().map(char::len_utf8)
}
