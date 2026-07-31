//! The `io_lib:format/2` (= `fwrite/2`) control-sequence interpreter.
//!
//! Ported from `io_lib_format.erl`: `scan`/`collect_cseq` (parse a control
//! sequence into width / adjust / precision / pad / modifiers / control
//! char), then `control_small`/`control_limited` (render each directive).
//!
//! The interpreter is a single linear pass over the format string. Unlike
//! OTP's two-pass `build` (which exists to apportion a `chars_limit` budget
//! across `~p`/`~s` fields), this renderer works directly: `chars_limit` is
//! not supported, so the budget machinery is unnecessary and the single
//! pass produces identical output to OTP for the unlimited case.

use erly_etf::Term;

use crate::error::IoLibError;
use crate::float;
use crate::write::{self, PrintableRange};

/// Field-width adjustment.
#[derive(Clone, Copy, PartialEq)]
enum Adjust {
    Left,
    Right,
}

/// A parsed control sequence (OTP's `format_spec` map). The `k` modifier
/// maps to [`Spec::map_sort`] (`maps_order => ordered`); `K` (a custom
/// ordering fun / `reversed`) remains out of scope.
struct Spec {
    width: Option<i32>,
    adjust: Adjust,
    precision: Option<i32>,
    pad: char,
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
/// out of range), or when a nested chardata argument exceeds the
/// recursion cap.
pub fn format(format: &str, args: &[Term]) -> Result<String, IoLibError> {
    format_with_printable_range(format, args, PrintableRange::Latin1)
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
/// out of range, or a nested chardata argument that exceeds the recursion
/// cap.
pub fn format_with_printable_range(
    format: &str,
    args: &[Term],
    range: PrintableRange,
) -> Result<String, IoLibError> {
    let bytes = format.as_bytes();
    let mut out = String::new();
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
            continue;
        }
        // Control sequence beginning at the `~`.
        let cseq_start = i;
        i += 1; // consume `~`
        let (spec, next_i) = collect_cseq(format, i, args, &mut arg_idx, cseq_start)?;
        i = next_i;
        render_control(&mut out, &spec, args, &mut arg_idx, range)?;
    }

    if arg_idx != args.len() {
        return Err(IoLibError::TooManyArguments {
            extra: args.len() - arg_idx,
        });
    }
    Ok(out)
}

/// Parse one control sequence (everything after the `~`). Mirrors
/// `collect_cseq`: field width, precision, pad char, modifiers, control char.
fn collect_cseq(
    fmt: &str,
    mut i: usize,
    args: &[Term],
    arg_idx: &mut usize,
    cseq_start: usize,
) -> Result<(Spec, usize), IoLibError> {
    let bytes = fmt.as_bytes();

    // Field width: optional leading `-`, then `*` (argument) or digits.
    let (width, adjust);
    let mut neg = false;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    }
    let (fw, ni) = field_value(fmt, i, args, arg_idx)?;
    i = ni;
    match fw {
        Some(v) => {
            let signed = if neg { -v } else { v };
            if signed < 0 {
                width = Some(-signed);
                adjust = Adjust::Left;
            } else {
                width = Some(signed);
                adjust = Adjust::Right;
            }
        }
        None => {
            width = None;
            adjust = Adjust::Right;
        }
    }

    // Precision: `.` then `*` or digits.
    let mut precision = None;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let (p, ni) = field_value(fmt, i, args, arg_idx)?;
        i = ni;
        precision = p;
    }

    // Pad char: `.` then `*` (argument) or a literal char.
    let mut pad = ' ';
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        if i < bytes.len() && bytes[i] == b'*' {
            i += 1;
            let arg = take_arg(args, arg_idx, '.')?;
            let pv = int_arg(arg, '.')?;
            let pb = u8::try_from(pv).map_err(|_| IoLibError::PadCharOutOfRange { value: pv })?;
            pad = pb as char;
        } else {
            let ch = next_char(fmt, i);
            pad = ch;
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
                // term order (via `erly_etf::compare_terms`) at render time.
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
fn field_value(
    fmt: &str,
    i: usize,
    args: &[Term],
    arg_idx: &mut usize,
) -> Result<(Option<i32>, usize), IoLibError> {
    let bytes = fmt.as_bytes();
    if i < bytes.len() && bytes[i] == b'*' {
        let arg = take_arg(args, arg_idx, '*')?;
        let v = int_arg(arg, '*')?;
        let v32 = i32::try_from(v).map_err(|_| IoLibError::FieldValueOverflow {
            control: '*',
            value: v,
        })?;
        return Ok((Some(v32), i + 1));
    }
    if i < bytes.len() && bytes[i].is_ascii_digit() {
        let mut j = i;
        let mut v: i64 = 0;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            v = v
                .checked_mul(10)
                .and_then(|v| v.checked_add(i64::from(bytes[j] - b'0')))
                .ok_or(IoLibError::FieldValueOverflow {
                    control: '?',
                    value: i64::MAX,
                })?;
            j += 1;
        }
        let v32 = i32::try_from(v).map_err(|_| IoLibError::FieldValueOverflow {
            control: '?',
            value: v,
        })?;
        return Ok((Some(v32), j));
    }
    Ok((None, i))
}

/// Dispatch and render a single control sequence.
fn render_control(
    out: &mut String,
    spec: &Spec,
    args: &[Term],
    arg_idx: &mut usize,
    range: PrintableRange,
) -> Result<(), IoLibError> {
    let c = spec.control;
    match c {
        '~' => {
            out.push_str(&char_field('~', spec)?);
        }
        'n' => {
            out.push_str(&newline_field(spec)?);
        }
        'i' => {
            // Ignore the next argument.
            take_arg(args, arg_idx, 'i')?;
        }
        'c' => {
            let arg = take_arg(args, arg_idx, 'c')?;
            let code = int_arg(arg, 'c')?;
            let ch = if spec.unicode {
                char::from_u32(code as u32).unwrap_or('\u{FFFD}')
            } else {
                ((code & 0xFF) as u8) as char
            };
            out.push_str(&char_field(ch, spec)?);
        }
        's' => {
            let arg = take_arg(args, arg_idx, 's')?;
            let s = string_arg(arg, spec.unicode)?;
            out.push_str(&string_field(&s, spec)?);
        }
        'w' => {
            let arg = take_arg(args, arg_idx, 'w')?;
            let s = write::write_mode(arg, -1, spec.map_sort);
            out.push_str(&term_field(&s, spec));
        }
        'W' => {
            let arg = take_arg(args, arg_idx, 'W')?;
            let depth_arg = take_arg(args, arg_idx, 'W')?;
            let dv = int_arg(depth_arg, 'W')?;
            let depth = i32::try_from(dv).map_err(|_| IoLibError::FieldValueOverflow {
                control: 'W',
                value: dv,
            })?;
            let s = write::write_mode(arg, depth, spec.map_sort);
            out.push_str(&term_field(&s, spec));
        }
        'p' => {
            let arg = take_arg(args, arg_idx, 'p')?;
            let s =
                write::print_single_line(arg, -1, spec.strings, spec.unicode, spec.map_sort, range);
            out.push_str(&term_field(&s, spec));
        }
        'P' => {
            let arg = take_arg(args, arg_idx, 'P')?;
            let depth_arg = take_arg(args, arg_idx, 'P')?;
            let dv = int_arg(depth_arg, 'P')?;
            let depth = i32::try_from(dv).map_err(|_| IoLibError::FieldValueOverflow {
                control: 'P',
                value: dv,
            })?;
            let s = write::print_single_line(
                arg,
                depth,
                spec.strings,
                spec.unicode,
                spec.map_sort,
                range,
            );
            out.push_str(&term_field(&s, spec));
        }
        'e' => {
            let arg = take_arg(args, arg_idx, 'e')?;
            let f = float_arg(arg, 'e')?;
            let p = spec.precision.unwrap_or(6);
            // OTP guard: P >= 2 for ~e.
            if p < 2 {
                return Err(IoLibError::BadPrecision {
                    control: 'e',
                    value: i64::from(p),
                    expected: ">= 2",
                });
            }
            let body = float::float_e(f, p);
            out.push_str(&fixed_float_field(&body, spec));
        }
        'f' => {
            let arg = take_arg(args, arg_idx, 'f')?;
            let f = float_arg(arg, 'f')?;
            let p = spec.precision.unwrap_or(6);
            if p < 1 {
                return Err(IoLibError::BadPrecision {
                    control: 'f',
                    value: i64::from(p),
                    expected: ">= 1",
                });
            }
            let body = float::float_f(f, p);
            out.push_str(&fixed_float_field(&body, spec));
        }
        'g' => {
            let arg = take_arg(args, arg_idx, 'g')?;
            let f = float_arg(arg, 'g')?;
            let p = spec.precision.unwrap_or(6);
            if p < 1 {
                return Err(IoLibError::BadPrecision {
                    control: 'g',
                    value: i64::from(p),
                    expected: ">= 1",
                });
            }
            let body = float::float_g(f, p);
            out.push_str(&fixed_float_field(&body, spec));
        }
        'b' => integer_radix(out, spec, args, arg_idx, 'b', None, true)?,
        'B' => integer_radix(out, spec, args, arg_idx, 'B', None, false)?,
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
        '+' => integer_radix(out, spec, args, arg_idx, '+', Some(true), true)?,
        '#' => integer_radix(out, spec, args, arg_idx, '#', Some(true), false)?,
        other => {
            return Err(IoLibError::UnknownControl {
                control: other,
                offset: spec.cseq_start,
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Integer directives
// ---------------------------------------------------------------------------

/// `~b`/`~B`/`~+`/`~#`: render an integer in the precision-supplied base.
/// `self_prefix` true means prepend "<base>#" (the `~+`/`~#` forms).
fn integer_radix(
    out: &mut String,
    spec: &Spec,
    args: &[Term],
    arg_idx: &mut usize,
    control: char,
    self_prefix: Option<bool>,
    lowercase: bool,
) -> Result<(), IoLibError> {
    let arg = take_arg(args, arg_idx, control)?;
    let n = int_arg(arg, control)?;
    let base = base_from_precision(spec.precision, control)?;
    let mut digits = render_radix(n, base, lowercase);
    if self_prefix.is_some() {
        insert_base_prefix(&mut digits, base);
    }
    push_term_field_no_precision(out, &digits, spec);
    Ok(())
}

/// `~x`/`~X`: integer with a caller-supplied prefix.
fn integer_with_prefix(
    out: &mut String,
    spec: &Spec,
    arg: &Term,
    control: char,
    prefix: &str,
    lowercase: bool,
) -> Result<(), IoLibError> {
    let n = int_arg(arg, control)?;
    let base = base_from_precision(spec.precision, control)?;
    let mut digits = render_radix(n, base, lowercase);
    insert_integer_prefix(&mut digits, prefix);
    push_term_field_no_precision(out, &digits, spec);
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
        // integer_to_list/2 emits uppercase; cond_lowercase lowercases.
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

fn prefix_arg_to_string(arg: &Term, control: char) -> Result<String, IoLibError> {
    match arg {
        Term::Atom(a) => Ok(a.as_str().to_string()),
        // A character list (deep-char-list per OTP). OTP's `control_small`
        // accepts atoms or `io_lib:deep_char_list`-conformant lists (integers).
        // Binaries are rejected via the catch-all `badarg` in `control_small`.
        // No binary can reach here, so the latin1/unicode split is moot; pass
        // unicode=true to keep accepting full codepoints (deep_char_list).
        Term::List { .. } | Term::Nil => string_arg(arg, true).map_err(|e| match e {
            IoLibError::WrongArgumentType { got, .. } => IoLibError::WrongArgumentType {
                control,
                expected: "an atom or character-list prefix",
                got,
            },
            other => other,
        }),
        _ => Err(IoLibError::wrong_type(
            control,
            "an atom or character-list prefix",
            arg,
        )),
    }
}

// ---------------------------------------------------------------------------
// Field formatting (term/string/char/float padding + adjust)
// ---------------------------------------------------------------------------

/// `io_lib_format:term/6`: pad/truncate a pre-rendered term to the field.
fn term_field(s: &str, spec: &Spec) -> String {
    if spec.width.is_none() && spec.precision.is_none() {
        return s.to_owned();
    }
    let len = s.chars().count() as i32;
    match (spec.width, spec.precision) {
        (None, None) => unreachable!("handled before length calculation"),
        (None, Some(p)) => term_pad(s, len, p, p, spec.pad, spec.adjust),
        (Some(f), p0) => {
            let p = match p0 {
                None => f,
                Some(pp) => pp.min(f),
            }
            .min(len);
            term_pad(s, len, f, p, spec.pad, spec.adjust)
        }
    }
}

/// Integer directives (`~b`/`~B`/`~x`/`~X`/`~#`/`~+`) consume the precision
/// as the radix, so OTP's `unprefixed_integer`/`prefixed_integer` pass
/// precision `none` to `term`. Only the field width pads.
fn push_term_field_no_precision(out: &mut String, s: &str, spec: &Spec) {
    if spec.width.is_none() {
        out.push_str(s);
        return;
    }
    let len = s.chars().count() as i32;
    let field = match spec.width {
        None => unreachable!("handled before length calculation"),
        Some(f) => {
            let p = f.min(len);
            term_pad(s, len, f, p, spec.pad, spec.adjust)
        }
    };
    out.push_str(&field);
}

fn term_pad(s: &str, len: i32, f: i32, p: i32, pad: char, adjust: Adjust) -> String {
    if len > p {
        // Overflow: P pad chars (the `chars($*, P)` -- `*` overflow marker).
        adjust_string("*".repeat(p.max(0) as usize), f - p, pad, adjust)
    } else {
        adjust_string(s.to_owned(), f - len, pad, adjust)
    }
}

/// `io_lib_format:string/6`.
fn string_field(s: &str, spec: &Spec) -> Result<String, IoLibError> {
    if spec.width.is_none() && spec.precision.is_none() {
        return Ok(s.to_owned());
    }
    let n = s.chars().count() as i32;
    Ok(match (spec.width, spec.precision) {
        (None, None) => unreachable!("handled before length calculation"),
        (Some(f), None) => string_field_pad(s, f, n, spec.pad, spec.adjust),
        (None, Some(p)) => string_field_pad(s, p, n, spec.pad, Adjust::Left),
        (Some(f), Some(p)) if f >= p => {
            if f > p {
                if n > p {
                    adjust_string(truncate(s, p), f - p, spec.pad, spec.adjust)
                } else if n < p {
                    let mut data = s.to_owned();
                    data.extend(std::iter::repeat_n(spec.pad, (p - n) as usize));
                    adjust_string(data, f - p, spec.pad, spec.adjust)
                } else {
                    adjust_string(s.to_owned(), f - p, spec.pad, spec.adjust)
                }
            } else {
                string_field_pad(s, f, n, spec.pad, spec.adjust)
            }
        }
        (Some(width), Some(precision)) => {
            return Err(IoLibError::FieldWidthBelowPrecision {
                control: spec.control,
                width,
                precision,
            });
        }
    })
}

fn string_field_pad(s: &str, f: i32, n: i32, pad: char, adjust: Adjust) -> String {
    if n > f {
        truncate(s, f)
    } else if n < f {
        adjust_string(s.to_owned(), f - n, pad, adjust)
    } else {
        s.to_owned()
    }
}

fn truncate(s: &str, n: i32) -> String {
    let count = n.max(0) as usize;
    match s.char_indices().nth(count) {
        Some((end, _)) => s[..end].to_owned(),
        None => s.to_owned(),
    }
}

/// `io_lib_format:char/5`.
fn char_field(c: char, spec: &Spec) -> Result<String, IoLibError> {
    Ok(match (spec.width, spec.precision) {
        (None, None) => c.to_string(),
        (Some(f), None) => repeat_char(c, f),
        (None, Some(p)) => repeat_char(c, p),
        (Some(f), Some(p)) if f >= p => {
            adjust_string(repeat_char(c, p), f - p, spec.pad, spec.adjust)
        }
        (Some(width), Some(precision)) => {
            return Err(IoLibError::FieldWidthBelowPrecision {
                control: spec.control,
                width,
                precision,
            });
        }
    })
}

/// `io_lib_format:newline/4`. The precision is ignored, as OTP ignores it;
/// a left adjustment has no clause at all.
fn newline_field(spec: &Spec) -> Result<String, IoLibError> {
    match (spec.width, spec.adjust) {
        (None, _) => Ok("\n".to_string()),
        (Some(f), Adjust::Right) => Ok(repeat_char('\n', f)),
        (Some(_), Adjust::Left) => Err(IoLibError::LeftAdjustedNewline),
    }
}

/// Float `~e`/`~f`/`~g` field: OTP passes `F` as the precision to `term`
/// (`term(Body, F, Adj, F, Pad, latin1)`), so the field both pads and
/// truncates at the field width.
fn fixed_float_field(body: &str, spec: &Spec) -> String {
    match spec.width {
        None => body.to_string(),
        Some(f) => {
            let len = body.chars().count() as i32;
            let p = f.min(len);
            term_pad(body, len, f, p, spec.pad, spec.adjust)
        }
    }
}

fn repeat_char(c: char, n: i32) -> String {
    std::iter::repeat_n(c, n.max(0) as usize).collect()
}

/// `io_lib_format:adjust/3`: pad on the right for left-adjust, left for
/// right-adjust.
fn adjust_string(mut data: String, pad_count: i32, pad: char, adjust: Adjust) -> String {
    if pad_count <= 0 {
        return data;
    }
    let padding: String = std::iter::repeat_n(pad, pad_count as usize).collect();
    match adjust {
        Adjust::Left => {
            data.push_str(&padding);
            data
        }
        Adjust::Right => {
            let mut out = padding;
            out.push_str(&data);
            out
        }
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

/// Extract an integer value (the modifier `*`, `~c` codepoint, depth, radix
/// integers). Handles SmallInteger/Integer/BigInt(within i64).
fn int_arg(arg: &Term, control: char) -> Result<i64, IoLibError> {
    match arg {
        Term::SmallInteger(v) => Ok(i64::from(*v)),
        Term::Integer(v) => Ok(i64::from(*v)),
        Term::BigInt(_) => bigint_to_i64(arg)
            .ok_or_else(|| IoLibError::wrong_type(control, "an integer that fits in i64", arg)),
        _ => {
            if control == '*' || control == '.' {
                Err(IoLibError::BadModifierArgument {
                    got: erly_etf::describe_term(arg),
                })
            } else {
                Err(IoLibError::wrong_type(control, "an integer", arg))
            }
        }
    }
}

fn bigint_to_i64(arg: &Term) -> Option<i64> {
    let Term::BigInt(b) = arg else { return None };
    let mut mag: i128 = 0;
    let mut shift = 0u32;
    for (i, &d) in b.digits.iter().enumerate() {
        if i >= 16 {
            return None;
        }
        mag |= i128::from(d) << shift;
        shift += 8;
    }
    let signed = match b.sign {
        erly_etf::Sign::Negative => -mag,
        erly_etf::Sign::Positive => mag,
    };
    i64::try_from(signed).ok()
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

/// Decode a binary argument to `~s`/`~ts` into a String.
///
/// Latin1 (plain `~s`): each byte becomes one char (`binary_to_list`).
/// Unicode (`~ts`): UTF-8 decode, falling back to the latin1 byte mapping
/// when the bytes are not valid UTF-8, mirroring OTP's `cdata_to_chars`
/// binary branch, which catches a failed `unicode:characters_to_list` and
/// falls back to `binary_to_list`.
fn decode_string_binary(bytes: &[u8], unicode: bool) -> String {
    if unicode {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => bytes.iter().map(|&b| b as char).collect(),
        }
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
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
/// cap rejected input OTP accepts. See `docs/stewardship/resilience.md`,
/// "Input depth uses heap worklists too".
///
/// Improper tails do not consume a frame: a list's tail is visited after its
/// frame is popped, so a right-nested `[1|[2|[3|...]]]` chain walks in
/// constant frame-stack space.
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

/// Append one non-list chardata item to `out`.
fn flatten_chardata_leaf(term: &Term, out: &mut String, unicode: bool) -> Result<(), IoLibError> {
    match term {
        Term::Nil => Ok(()),
        Term::SmallInteger(v) => char::from_u32(u32::from(*v))
            .map(|ch| out.push(ch))
            .ok_or_else(|| IoLibError::wrong_type('s', "a valid codepoint integer", term)),
        Term::Integer(v) if *v >= 0 => {
            // OTP's `iolist_to_chars/1` (used by plain `~s`, latin1 mode)
            // gates on `C >= 0, C =< 255`. Any integer above 255 fails the
            // guard and is treated as a nested list, which then fails with
            // `function_clause` -> `badarg` (OTP `io_lib_format.erl:789-793`).
            // OTP's `cdata_to_chars/1` (used by `~ts`, unicode mode) accepts
            // any non-negative integer as a codepoint (`is_integer(C)`, no
            // upper bound). Mirror both gates:
            if !unicode && *v > 255 {
                return Err(IoLibError::wrong_type(
                    's',
                    "a latin1 codepoint (0..=255)",
                    term,
                ));
            }
            char::from_u32(*v as u32)
                .map(|ch| out.push(ch))
                .ok_or_else(|| IoLibError::wrong_type('s', "a valid codepoint integer", term))
        }
        // OTP's `cdata_to_chars` accepts any integer codepoint via `is_integer/1`
        // with no upper bound, so a bignum-encoded codepoint is valid for `~ts`.
        // OTP's `iolist_to_chars` (latin1 `~s`) rejects any value > 255, which
        // includes bignums since they cannot fit in a latin1 byte. The erly
        // decoder never normalises a SMALL_BIG/LARGE_BIG down to Integer, so a
        // bignum arrives here as BigInt. In non-unicode (latin1 `~s`) mode,
        // every BigInt exceeds 255 and is rejected. In unicode (`~ts`) mode,
        // accept non-negative bignums that are valid Unicode scalar values.
        Term::BigInt(_) => {
            if !unicode {
                // Any bignum is > 255, so it's always a latin1 error for `~s`.
                return Err(IoLibError::wrong_type(
                    's',
                    "a latin1 codepoint (0..=255)",
                    term,
                ));
            }
            bigint_to_i64(term)
                .filter(|v| *v >= 0)
                .and_then(|v| u32::try_from(v).ok())
                .and_then(char::from_u32)
                .map(|ch| out.push(ch))
                .ok_or_else(|| IoLibError::wrong_type('s', "a valid codepoint integer", term))
        }
        Term::Binary(bytes) => {
            out.push_str(&decode_string_binary(bytes, unicode));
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
