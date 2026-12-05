//! Zero-AST streaming ETF decoding (`EtfVisitor`) and encoding (`EtfSink`).
//!
//! [`visit_with_prefix`], [`visit_term`], and
//! [`visit_term_resolving_cache_refs`] walk version-131 ETF byte streams with
//! an explicit heap work stack and invoke [`EtfVisitor`] callbacks directly
//! without materializing an intermediate [`Term`](crate::Term) AST. Borrowed
//! leaf payloads (`visit_binary`, `visit_bit_binary`, `visit_big_int`,
//! `visit_string_bytes`) borrow directly from the input slice; for
//! compressed input, `visit_with_prefix` inflates the body into an
//! internal buffer it owns for the duration of the visit, so borrowed
//! payloads then reference that inflated backing rather than the
//! caller's slice.
//!
//! [`EtfSink`] provides the streaming encode counterpart, emitting canonical ETF
//! wire bytes into a caller-owned `Vec<u8>` without constructing `Term` nodes
//! and implementing [`EtfVisitor`] so streams can be filtered or re-encoded
//! directly.

use alloc::vec::Vec;

use erly_symbols::{Atom, Pid, Port, Ref};
use smallvec::SmallVec;

use crate::decode::{Decoder, LARGE_BIG_DIGIT_BYTE_CAP, VERSION_BYTE, tag};
use crate::encode::{
    Encoder, TAG_BINARY_EXT, TAG_EXPORT_EXT, TAG_INTEGER_EXT, TAG_LIST_EXT, TAG_MAP_EXT,
    TAG_NEW_FLOAT_EXT, TAG_NEW_FUN_EXT, TAG_NEW_PID_EXT, TAG_NEWER_REFERENCE_EXT, TAG_NIL_EXT,
    TAG_RECORD_EXT, TAG_SMALL_INTEGER_EXT, TAG_STRING_EXT, TAG_V4_PORT_EXT,
    VERSION_BYTE as ENC_VERSION_BYTE,
};
use crate::error::DecodeError;
use crate::term::{EtfFloat, Sign};
use crate::{EncodeOpts, MinorVersion};

/// Header fields of a `NEW_FUN_EXT` (tag 112) closure streamed before its
/// captured free variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFunHeader {
    /// Advertised wire size, including the `Size` field itself.
    pub size: u32,
    /// Closure arity excluding captured free variables.
    pub arity: u8,
    /// 16-byte module uniqueness hash.
    pub uniq: [u8; 16],
    /// Local fun table index.
    pub index: u32,
    /// Defining module atom.
    pub module: Atom,
    /// Legacy fun index.
    pub old_index: i32,
    /// Legacy uniqueness integer.
    pub old_uniq: i32,
    /// Creator process identifier.
    pub pid: Pid,
}

/// Streaming visitor over an ETF wire payload without intermediate [`Term`](crate::Term) allocation.
///
/// Compound traversal uses an explicit work stack so deeply nested payloads do
/// not consume the Rust call stack. Note that because no `Term` AST is built,
/// duplicate-key detection inside `MAP_EXT` is not performed here; use
/// [`crate::decode_with_prefix`] / [`crate::decode_term`] when full duplicate-key
/// validation is required.
///
/// Visits are incremental. A failed decode or callback can leave earlier
/// callbacks visible and compound begin callbacks unmatched. Discard or reset
/// any partial visitor state before starting another visit.
pub trait EtfVisitor {
    /// Error type returned by visitor callbacks (must accept [`DecodeError`]).
    type Error: From<DecodeError>;

    /// Visit a `SMALL_INTEGER_EXT` (tag 97) value.
    fn visit_small_integer(&mut self, value: u8) -> Result<(), Self::Error>;
    /// Visit an `INTEGER_EXT` (tag 98) value.
    fn visit_integer(&mut self, value: i32) -> Result<(), Self::Error>;
    /// Visit a `SMALL_BIG_EXT` / `LARGE_BIG_EXT` value borrowing its little-endian magnitude bytes.
    fn visit_big_int(&mut self, sign: Sign, digits_le: &[u8]) -> Result<(), Self::Error>;
    /// Visit a finite `NEW_FLOAT_EXT` / `FLOAT_EXT` float value.
    fn visit_float(&mut self, value: EtfFloat) -> Result<(), Self::Error>;
    /// Visit an atom decoded from any UTF-8, Latin-1, or resolved cache-ref tag.
    fn visit_atom(&mut self, atom: Atom) -> Result<(), Self::Error>;
    /// Visit `NIL_EXT` (tag 106).
    fn visit_nil(&mut self) -> Result<(), Self::Error>;
    /// Visit a `BINARY_EXT` (tag 109) borrowing directly from the input slice.
    fn visit_binary(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Visit a `BIT_BINARY_EXT` (tag 77) borrowing its backing bytes (`bits_in_last_byte` in `1..=8`).
    fn visit_bit_binary(&mut self, bytes: &[u8], bits_in_last_byte: u8) -> Result<(), Self::Error>;
    /// Visit a non-empty `STRING_EXT` (tag 107) borrowing its raw byte slice.
    fn visit_string_bytes(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Visit a `NEW_PID_EXT` / `PID_EXT`.
    fn visit_pid(&mut self, pid: Pid) -> Result<(), Self::Error>;
    /// Visit a `V4_PORT_EXT` / `NEW_PORT_EXT` / `PORT_EXT`.
    fn visit_port(&mut self, port: Port) -> Result<(), Self::Error>;
    /// Visit a `NEWER_REFERENCE_EXT` / `NEW_REFERENCE_EXT` / `REFERENCE_EXT`.
    fn visit_reference(&mut self, reference: Ref) -> Result<(), Self::Error>;
    /// Visit an `EXPORT_EXT` (tag 113).
    fn visit_export(&mut self, module: Atom, function: Atom, arity: u8) -> Result<(), Self::Error>;

    /// Begin a `SMALL_TUPLE_EXT` / `LARGE_TUPLE_EXT` with `arity` elements.
    fn begin_tuple(&mut self, arity: usize) -> Result<(), Self::Error>;
    /// Finish the current tuple after `arity` element visits.
    fn end_tuple(&mut self) -> Result<(), Self::Error>;

    /// Begin a non-empty `LIST_EXT` with `len` proper elements followed by a tail.
    fn begin_list(&mut self, len: usize) -> Result<(), Self::Error>;
    /// Transition from the proper elements of a `LIST_EXT` to its tail term.
    fn begin_list_tail(&mut self) -> Result<(), Self::Error>;
    /// Finish the current list after its tail term completes.
    fn end_list(&mut self) -> Result<(), Self::Error>;

    /// Begin a `MAP_EXT` with `len` key/value pairs.
    fn begin_map(&mut self, len: usize) -> Result<(), Self::Error>;
    /// Transition from a map entry's key to its value term.
    fn begin_map_value(&mut self) -> Result<(), Self::Error>;
    /// Finish the current map after all `len` pairs complete.
    fn end_map(&mut self) -> Result<(), Self::Error>;

    /// Begin a `NEW_FUN_EXT` (tag 112) closure before its `num_free` captured variables.
    fn begin_new_fun(&mut self, header: NewFunHeader, num_free: usize) -> Result<(), Self::Error>;
    /// Finish the current closure after all captured variables complete.
    fn end_new_fun(&mut self) -> Result<(), Self::Error>;

    /// Begin a `RECORD_EXT` with all field names in wire order.
    fn begin_native_record(
        &mut self,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: &[Atom],
    ) -> Result<(), Self::Error>;
    /// Begin the next field value inside the current native record.
    fn begin_native_record_field(&mut self, name: Atom) -> Result<(), Self::Error>;
    /// Finish the current native record after all fields complete.
    fn end_native_record(&mut self) -> Result<(), Self::Error>;
}

enum VisitFrame {
    Tuple {
        remaining: usize,
    },
    List {
        remaining_elements: usize,
        in_tail: bool,
    },
    Map {
        remaining_pairs: usize,
        expecting_value: bool,
    },
    NewFun {
        remaining_free_vars: usize,
    },
    NativeRecord {
        field_names: alloc::vec::IntoIter<Atom>,
    },
}

/// Stream a complete standalone ETF payload (leading `131` byte, including
/// optional outer `COMPRESSED` tag 80) into `visitor`.
///
/// Trailing bytes in the term body are checked after that term's callbacks
/// run. For compressed input, bytes after the zlib stream are checked before
/// any callbacks run, and the inflated body must hold exactly one term: the
/// tree decoder [`crate::decode_with_prefix`] ignores inner trailing bytes
/// after the first inner term instead.
///
/// # Errors
///
/// Returns `DecodeError` (converted into `V::Error`) on truncated, malformed, or
/// trailing bytes, or any visitor error returned by `visitor`.
pub fn visit_with_prefix<V: EtfVisitor>(bytes: &[u8], visitor: &mut V) -> Result<(), V::Error> {
    if bytes.is_empty() {
        return Err(DecodeError::Truncated.into());
    }
    if bytes[0] != VERSION_BYTE {
        return Err(DecodeError::BadVersionByte(bytes[0]).into());
    }
    let mut dec = Decoder::new(&bytes[1..]);
    let tag = dec.read_u8()?;
    if tag == tag::COMPRESSED {
        let inflated = dec.inflate_outer_compressed()?;
        let remaining = dec.remaining();
        if !remaining.is_empty() {
            return Err(DecodeError::TrailingBytes(remaining.len()).into());
        }
        let mut inner = Decoder::new(&inflated);
        visit_decoder_term(&mut inner, visitor)?;
        let inner_rem = inner.remaining();
        if !inner_rem.is_empty() {
            return Err(DecodeError::TrailingBytes(inner_rem.len()).into());
        }
        return Ok(());
    }
    visit_decoder_tagged(&mut dec, Some(tag), visitor)?;
    let remaining = dec.remaining();
    if !remaining.is_empty() {
        return Err(DecodeError::TrailingBytes(remaining.len()).into());
    }
    Ok(())
}

/// Stream a single ETF term without a leading `131` version byte, returning the
/// unread trailing slice.
///
/// # Errors
///
/// Returns `DecodeError` (converted into `V::Error`) on truncated or malformed
/// input, or any visitor error returned by `visitor`.
pub fn visit_term<'a, V: EtfVisitor>(
    bytes: &'a [u8],
    visitor: &mut V,
) -> Result<&'a [u8], V::Error> {
    let mut dec = Decoder::new(bytes);
    visit_decoder_term(&mut dec, visitor)?;
    Ok(dec.remaining())
}

/// Stream a single ETF term without a version-byte prefix while resolving
/// `ATOM_CACHE_REF` (tag 82) entries against `attab`, returning the unread
/// trailing slice.
///
/// # Errors
///
/// Returns `DecodeError` (converted into `V::Error`) on truncated, malformed, or
/// out-of-range atom cache references, or any visitor error returned by `visitor`.
pub fn visit_term_resolving_cache_refs<'a, V: EtfVisitor>(
    bytes: &'a [u8],
    attab: &[Atom],
    visitor: &mut V,
) -> Result<&'a [u8], V::Error> {
    let mut dec = Decoder::new_resolving_cache_refs(bytes, attab);
    visit_decoder_term(&mut dec, visitor)?;
    Ok(dec.remaining())
}

fn visit_decoder_term<V: EtfVisitor>(
    dec: &mut Decoder<'_, '_>,
    visitor: &mut V,
) -> Result<(), V::Error> {
    visit_decoder_tagged(dec, None, visitor)
}

fn visit_decoder_tagged<V: EtfVisitor>(
    dec: &mut Decoder<'_, '_>,
    mut first_tag: Option<u8>,
    visitor: &mut V,
) -> Result<(), V::Error> {
    let mut frames: SmallVec<[VisitFrame; 8]> = SmallVec::new();
    let mut started = false;

    loop {
        while let Some(frame) = frames.last_mut() {
            match frame {
                VisitFrame::Tuple { remaining } => {
                    if *remaining == 0 {
                        frames.pop();
                        visitor.end_tuple()?;
                    } else {
                        *remaining -= 1;
                        break;
                    }
                }
                VisitFrame::List {
                    remaining_elements,
                    in_tail,
                } => {
                    if *remaining_elements > 0 {
                        *remaining_elements -= 1;
                        break;
                    } else if !*in_tail {
                        *in_tail = true;
                        visitor.begin_list_tail()?;
                        break;
                    } else {
                        frames.pop();
                        visitor.end_list()?;
                    }
                }
                VisitFrame::Map {
                    remaining_pairs,
                    expecting_value,
                } => {
                    if *expecting_value {
                        *expecting_value = false;
                        visitor.begin_map_value()?;
                        break;
                    } else if *remaining_pairs > 0 {
                        *remaining_pairs -= 1;
                        *expecting_value = true;
                        break;
                    } else {
                        frames.pop();
                        visitor.end_map()?;
                    }
                }
                VisitFrame::NewFun {
                    remaining_free_vars,
                } => {
                    if *remaining_free_vars == 0 {
                        frames.pop();
                        visitor.end_new_fun()?;
                    } else {
                        *remaining_free_vars -= 1;
                        break;
                    }
                }
                VisitFrame::NativeRecord { field_names } => {
                    if let Some(name) = field_names.next() {
                        visitor.begin_native_record_field(name)?;
                        break;
                    } else {
                        frames.pop();
                        visitor.end_native_record()?;
                    }
                }
            }
        }

        if started && frames.is_empty() {
            return Ok(());
        }
        started = true;

        loop {
            let t = match first_tag.take() {
                Some(tag) => tag,
                None => dec.read_u8()?,
            };
            match t {
                tag::ATOM_CACHE_REF => {
                    if let Some(attab) = dec.attab {
                        let tix = dec.read_u8()? as usize;
                        let atom = attab
                            .get(tix)
                            .cloned()
                            .ok_or(DecodeError::InvalidAtomCacheRef { tix: tix as u8 })?;
                        visitor.visit_atom(atom)?;
                        break;
                    }
                    return Err(DecodeError::AtomCacheRef.into());
                }
                tag::LOCAL_EXT => return Err(DecodeError::LocalExt.into()),
                tag::FUN_EXT => return Err(DecodeError::RemovedFunExt.into()),
                tag::COMPRESSED => return Err(DecodeError::CompressedNotOuter.into()),
                tag::SMALL_INTEGER_EXT => {
                    let v = dec.read_u8()?;
                    visitor.visit_small_integer(v)?;
                    break;
                }
                tag::INTEGER_EXT => {
                    let v = dec.read_i32()?;
                    visitor.visit_integer(v)?;
                    break;
                }
                tag::SMALL_BIG_EXT => {
                    let n = dec.read_u8()? as usize;
                    visit_bigint(dec, n, visitor)?;
                    break;
                }
                tag::LARGE_BIG_EXT => {
                    let n = usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    if n > LARGE_BIG_DIGIT_BYTE_CAP {
                        return Err(DecodeError::BigIntTooLarge {
                            declared: n,
                            cap: LARGE_BIG_DIGIT_BYTE_CAP,
                        }
                        .into());
                    }
                    visit_bigint(dec, n, visitor)?;
                    break;
                }
                tag::NEW_FLOAT_EXT => {
                    let f = dec.read_f64()?;
                    let float = EtfFloat::try_from(f).map_err(|_| DecodeError::NonFiniteFloat)?;
                    visitor.visit_float(float)?;
                    break;
                }
                tag::FLOAT_EXT => {
                    let float = dec.read_legacy_float_val()?;
                    visitor.visit_float(float)?;
                    break;
                }
                tag::ATOM_UTF8_EXT
                | tag::SMALL_ATOM_UTF8_EXT
                | tag::ATOM_EXT
                | tag::SMALL_ATOM_EXT => {
                    let atom = dec.decode_atom_for_tag(t)?;
                    visitor.visit_atom(atom)?;
                    break;
                }
                tag::SMALL_TUPLE_EXT => {
                    let arity = dec.read_u8()? as usize;
                    visitor.begin_tuple(arity)?;
                    if arity == 0 {
                        visitor.end_tuple()?;
                    } else {
                        frames.push(VisitFrame::Tuple { remaining: arity });
                    }
                    break;
                }
                tag::LARGE_TUPLE_EXT => {
                    let arity =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    const MAX_TUPLE_ARITY: u32 = (1 << 24) - 1;
                    if arity as u32 > MAX_TUPLE_ARITY {
                        return Err(DecodeError::TupleArityTooLarge {
                            declared: arity as u32,
                            cap: MAX_TUPLE_ARITY,
                        }
                        .into());
                    }
                    visitor.begin_tuple(arity)?;
                    if arity == 0 {
                        visitor.end_tuple()?;
                    } else {
                        frames.push(VisitFrame::Tuple { remaining: arity });
                    }
                    break;
                }
                tag::NIL_EXT => {
                    visitor.visit_nil()?;
                    break;
                }
                tag::LIST_EXT => {
                    let len =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    if len == 0 {
                        // Zero-element LIST_EXT passes straight through to its tail term.
                        continue;
                    }
                    visitor.begin_list(len)?;
                    frames.push(VisitFrame::List {
                        remaining_elements: len,
                        in_tail: false,
                    });
                    break;
                }
                tag::STRING_EXT => {
                    let len = dec.read_u16()? as usize;
                    if len == 0 {
                        visitor.visit_nil()?;
                    } else {
                        let bytes = dec.read_bytes(len)?;
                        visitor.visit_string_bytes(bytes)?;
                    }
                    break;
                }
                tag::BINARY_EXT => {
                    let len =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    let bytes = dec.read_bytes(len)?;
                    visitor.visit_binary(bytes)?;
                    break;
                }
                tag::BIT_BINARY_EXT => {
                    let len =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    let bits = dec.read_u8()?;
                    if len == 0 || !(1..=8).contains(&bits) {
                        return Err(DecodeError::InvalidBitCount(bits).into());
                    }
                    let bytes = dec.read_bytes(len)?;
                    visitor.visit_bit_binary(bytes, bits)?;
                    break;
                }
                tag::MAP_EXT => {
                    let arity =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    visitor.begin_map(arity)?;
                    if arity == 0 {
                        visitor.end_map()?;
                    } else {
                        frames.push(VisitFrame::Map {
                            remaining_pairs: arity,
                            expecting_value: false,
                        });
                    }
                    break;
                }
                tag::RECORD_EXT => {
                    let field_count =
                        usize::try_from(dec.read_u32()?).map_err(|_| DecodeError::Truncated)?;
                    let flags = dec.read_u8()?;
                    let is_exported = match flags {
                        0 => false,
                        1 => true,
                        other => return Err(DecodeError::InvalidRecordFlags(other).into()),
                    };
                    let module = dec.read_atom_term()?;
                    let name = dec.read_atom_term()?;
                    let mut field_names = Vec::with_capacity(field_count.min(64));
                    for _ in 0..field_count {
                        field_names.push(dec.read_atom_term()?);
                    }
                    visitor.begin_native_record(module, name, is_exported, &field_names)?;
                    if field_count == 0 {
                        visitor.end_native_record()?;
                    } else {
                        frames.push(VisitFrame::NativeRecord {
                            field_names: field_names.into_iter(),
                        });
                    }
                    break;
                }
                tag::NEW_PID_EXT => {
                    let pid = dec.read_new_pid_val()?;
                    visitor.visit_pid(pid)?;
                    break;
                }
                tag::PID_EXT => {
                    let pid = dec.read_pid_ext_val()?;
                    visitor.visit_pid(pid)?;
                    break;
                }
                tag::V4_PORT_EXT => {
                    let port = dec.read_v4_port_val()?;
                    visitor.visit_port(port)?;
                    break;
                }
                tag::NEW_PORT_EXT => {
                    let port = dec.read_new_port_ext_val()?;
                    visitor.visit_port(port)?;
                    break;
                }
                tag::PORT_EXT => {
                    let port = dec.read_port_ext_val()?;
                    visitor.visit_port(port)?;
                    break;
                }
                tag::NEWER_REFERENCE_EXT => {
                    let reference = dec.read_newer_reference_val()?;
                    visitor.visit_reference(reference)?;
                    break;
                }
                tag::NEW_REFERENCE_EXT => {
                    let reference = dec.read_new_reference_ext_val()?;
                    visitor.visit_reference(reference)?;
                    break;
                }
                tag::REFERENCE_EXT => {
                    let reference = dec.read_reference_ext_val()?;
                    visitor.visit_reference(reference)?;
                    break;
                }
                tag::EXPORT_EXT => {
                    let (module, function, arity) = dec.read_export_parts()?;
                    visitor.visit_export(module, function, arity)?;
                    break;
                }
                tag::NEW_FUN_EXT => {
                    let size = dec.read_u32()?;
                    let arity = dec.read_u8()?;
                    let uniq: [u8; 16] = dec.read_array()?;
                    let index = dec.read_u32()?;
                    let num_free = dec.read_u32()?;
                    if num_free > 255 {
                        return Err(
                            DecodeError::NewFunTooManyFreeVars { declared: num_free }.into()
                        );
                    }
                    let module = dec.read_atom_term()?;
                    let old_index = dec.read_integer_term()?;
                    let old_uniq = dec.read_integer_term()?;
                    let pid_tag = dec.read_u8()?;
                    let pid = dec.read_pid_for_tag(pid_tag)?;
                    let header = NewFunHeader {
                        size,
                        arity,
                        uniq,
                        index,
                        module,
                        old_index,
                        old_uniq,
                        pid,
                    };
                    let n = num_free as usize;
                    visitor.begin_new_fun(header, n)?;
                    if n == 0 {
                        visitor.end_new_fun()?;
                    } else {
                        frames.push(VisitFrame::NewFun {
                            remaining_free_vars: n,
                        });
                    }
                    break;
                }
                other => return Err(DecodeError::UnknownTag(other).into()),
            }
        }
    }
}

fn visit_bigint<V: EtfVisitor>(
    dec: &mut Decoder<'_, '_>,
    n: usize,
    visitor: &mut V,
) -> Result<(), V::Error> {
    let sign_byte = dec.read_u8()?;
    let sign = if sign_byte == 0 {
        Sign::Positive
    } else {
        Sign::Negative
    };
    let digits = dec.read_bytes(n)?;
    visitor.visit_big_int(sign, digits)
}

/// Streaming zero-AST ETF encoder writing directly into a caller-owned `Vec<u8>`.
///
/// Implements [`EtfVisitor`] so any ETF byte stream can be filtered or
/// canonicalized through `visit_term(bytes, &mut EtfSink::new(&mut out))`
/// without allocating a [`Term`](crate::Term) AST.
///
/// To recover after a failed visit, drop the sink, truncate the output to the
/// length saved before the visit, and construct a fresh sink. Dropping an
/// interrupted sink discards unfinished closure size patches.
pub struct EtfSink<'a> {
    enc: Encoder<'a>,
    new_fun_starts: Vec<usize>,
}

impl<'a> EtfSink<'a> {
    /// Create a streaming sink appending to `out` using `MinorVersion::V2`.
    pub fn new(out: &'a mut Vec<u8>) -> Self {
        Self::with_opts(out, EncodeOpts::default())
    }

    /// Create a streaming sink appending to `out` under `opts`.
    pub fn with_opts(out: &'a mut Vec<u8>, opts: EncodeOpts) -> Self {
        Self {
            enc: Encoder { out, opts },
            new_fun_starts: Vec::new(),
        }
    }

    /// Write the leading `131` ETF version byte.
    pub fn write_version(&mut self) {
        self.enc.push_u8(ENC_VERSION_BYTE);
    }

    /// Write a `SMALL_INTEGER_EXT` (tag 97).
    pub fn write_small_integer(&mut self, value: u8) {
        self.enc.push_u8(TAG_SMALL_INTEGER_EXT);
        self.enc.push_u8(value);
    }

    /// Write an `INTEGER_EXT` (tag 98).
    pub fn write_integer(&mut self, value: i32) {
        self.enc.push_u8(TAG_INTEGER_EXT);
        self.enc.push_i32_be(value);
    }

    /// Write a `SMALL_BIG_EXT` / `LARGE_BIG_EXT` from sign and little-endian digits.
    pub fn write_big_int(&mut self, sign: Sign, digits_le: &[u8]) {
        self.enc.write_bigint_parts(sign, digits_le);
    }

    /// Write a finite float matching the configured [`MinorVersion`].
    pub fn write_float(&mut self, value: EtfFloat) {
        let raw = f64::from(value);
        if self.enc.opts.minor_version == MinorVersion::V0 {
            self.enc.write_float_ext(raw);
        } else {
            self.enc.push_u8(TAG_NEW_FLOAT_EXT);
            self.enc.push_u64_be(raw.to_bits());
        }
    }

    /// Write an atom matching the configured [`MinorVersion`].
    pub fn write_atom(&mut self, atom: &Atom) {
        self.enc.write_atom(atom);
    }

    /// Write `NIL_EXT` (tag 106).
    pub fn write_nil(&mut self) {
        self.enc.push_u8(TAG_NIL_EXT);
    }

    /// Write a `BINARY_EXT` (tag 109).
    ///
    /// # Panics
    ///
    /// Panics when `bytes` exceeds the 4 GiB u32 wire field; such a
    /// payload has no ETF encoding, so writing a wrapped length would
    /// silently corrupt the output.
    pub fn write_binary(&mut self, bytes: &[u8]) {
        self.enc.write_binary_parts(bytes);
    }

    /// Write a `BIT_BINARY_EXT` (tag 77), emitting an empty `BINARY_EXT`
    /// when `bytes` is empty.
    ///
    /// # Panics
    ///
    /// Panics before any byte is appended when non-empty `bytes` exceeds
    /// the 4 GiB u32 wire field, or when `bits_in_last_byte` for
    /// non-empty `bytes` is outside `1..=8` (the count of significant
    /// bits in the final byte, high bits first, the same domain
    /// [`BitBinary`](crate::BitBinary) validates). Either value has no
    /// ETF encoding, and emitting a wrapped or out-of-range field would
    /// silently corrupt the output.
    pub fn write_bit_binary(&mut self, bytes: &[u8], bits_in_last_byte: u8) {
        if bytes.is_empty() {
            self.enc.push_u8(TAG_BINARY_EXT);
            self.enc.push_u32_be(0);
        } else {
            self.enc.write_bit_binary_parts(bytes, bits_in_last_byte);
        }
    }

    /// Write a `STRING_EXT` (tag 107) if non-empty and fitting `u16::MAX`, else `NIL_EXT` / `LIST_EXT`.
    pub fn write_string_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            self.write_nil();
        } else if let Ok(len16) = u16::try_from(bytes.len()) {
            self.enc.push_u8(TAG_STRING_EXT);
            self.enc.push_u16_be(len16);
            self.enc.push_bytes(bytes);
        } else {
            self.write_list_header(bytes.len());
            for &b in bytes {
                self.write_small_integer(b);
            }
            self.write_nil();
        }
    }

    /// Write a `NEW_PID_EXT` (tag 88).
    pub fn write_pid(&mut self, pid: &Pid) {
        self.enc.push_u8(TAG_NEW_PID_EXT);
        self.enc.write_atom(pid.node());
        self.enc.push_u32_be(pid.id());
        self.enc.push_u32_be(pid.serial());
        self.enc.push_u32_be(pid.creation());
    }

    /// Write a `V4_PORT_EXT` (tag 120).
    pub fn write_port(&mut self, port: &Port) {
        self.enc.push_u8(TAG_V4_PORT_EXT);
        self.enc.write_atom(port.node());
        self.enc.push_u64_be(port.id());
        self.enc.push_u32_be(port.creation());
    }

    /// Write a `NEWER_REFERENCE_EXT` (tag 90).
    pub fn write_reference(&mut self, reference: &Ref) {
        let ids = reference.ids();
        self.enc.push_u8(TAG_NEWER_REFERENCE_EXT);
        self.enc.push_u16_be(ids.len() as u16);
        self.enc.write_atom(reference.node());
        self.enc.push_u32_be(reference.creation());
        for &word in ids {
            self.enc.push_u32_be(word);
        }
    }

    /// Write an `EXPORT_EXT` (tag 113).
    pub fn write_export(&mut self, module: &Atom, function: &Atom, arity: u8) {
        self.enc.push_u8(TAG_EXPORT_EXT);
        self.enc.write_atom(module);
        self.enc.write_atom(function);
        self.write_small_integer(arity);
    }

    /// Write a `SMALL_TUPLE_EXT` / `LARGE_TUPLE_EXT` header; caller must follow with `arity` elements.
    pub fn write_tuple_header(&mut self, arity: usize) {
        self.enc.write_tuple_header(arity);
    }

    /// Write a `LIST_EXT` header; caller must follow with `len` elements and a tail term.
    ///
    /// # Panics
    ///
    /// Panics when `len` exceeds the 32-bit wire field; such a header
    /// has no ETF encoding, and a wrapped count would silently corrupt
    /// the output.
    pub fn write_list_header(&mut self, len: usize) {
        let len = u32::try_from(len).expect("LIST_EXT element count exceeds the u32 wire field");
        self.enc.push_u8(TAG_LIST_EXT);
        self.enc.push_u32_be(len);
    }

    /// Write a `MAP_EXT` header; caller must follow with `len` `(key, value)` term pairs.
    ///
    /// # Panics
    ///
    /// Panics when `len` exceeds the 32-bit wire field; such a header
    /// has no ETF encoding, and a wrapped count would silently corrupt
    /// the output.
    pub fn write_map_header(&mut self, len: usize) {
        let len = u32::try_from(len).expect("MAP_EXT pair count exceeds the u32 wire field");
        self.enc.push_u8(TAG_MAP_EXT);
        self.enc.push_u32_be(len);
    }

    /// Write a `RECORD_EXT` header and field names; caller must follow with `field_names.len()` field values.
    pub fn write_native_record_header(
        &mut self,
        module: &Atom,
        name: &Atom,
        is_exported: bool,
        field_names: &[Atom],
    ) {
        self.enc.push_u8(TAG_RECORD_EXT);
        self.enc.push_u32_be(field_names.len() as u32);
        self.enc.push_u8(u8::from(is_exported));
        self.enc.write_atom(module);
        self.enc.write_atom(name);
        for field_name in field_names {
            self.enc.write_atom(field_name);
        }
    }
}

impl EtfVisitor for EtfSink<'_> {
    type Error = DecodeError;

    fn visit_small_integer(&mut self, value: u8) -> Result<(), Self::Error> {
        self.write_small_integer(value);
        Ok(())
    }

    fn visit_integer(&mut self, value: i32) -> Result<(), Self::Error> {
        self.write_integer(value);
        Ok(())
    }

    fn visit_big_int(&mut self, sign: Sign, digits_le: &[u8]) -> Result<(), Self::Error> {
        self.write_big_int(sign, digits_le);
        Ok(())
    }

    fn visit_float(&mut self, value: EtfFloat) -> Result<(), Self::Error> {
        self.write_float(value);
        Ok(())
    }

    fn visit_atom(&mut self, atom: Atom) -> Result<(), Self::Error> {
        self.write_atom(&atom);
        Ok(())
    }

    fn visit_nil(&mut self) -> Result<(), Self::Error> {
        self.write_nil();
        Ok(())
    }

    fn visit_binary(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write_binary(bytes);
        Ok(())
    }

    fn visit_bit_binary(&mut self, bytes: &[u8], bits_in_last_byte: u8) -> Result<(), Self::Error> {
        self.write_bit_binary(bytes, bits_in_last_byte);
        Ok(())
    }

    fn visit_string_bytes(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.write_string_bytes(bytes);
        Ok(())
    }

    fn visit_pid(&mut self, pid: Pid) -> Result<(), Self::Error> {
        self.write_pid(&pid);
        Ok(())
    }

    fn visit_port(&mut self, port: Port) -> Result<(), Self::Error> {
        self.write_port(&port);
        Ok(())
    }

    fn visit_reference(&mut self, reference: Ref) -> Result<(), Self::Error> {
        self.write_reference(&reference);
        Ok(())
    }

    fn visit_export(&mut self, module: Atom, function: Atom, arity: u8) -> Result<(), Self::Error> {
        self.write_export(&module, &function, arity);
        Ok(())
    }

    fn begin_tuple(&mut self, arity: usize) -> Result<(), Self::Error> {
        self.write_tuple_header(arity);
        Ok(())
    }

    fn end_tuple(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn begin_list(&mut self, len: usize) -> Result<(), Self::Error> {
        self.write_list_header(len);
        Ok(())
    }

    fn begin_list_tail(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn end_list(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn begin_map(&mut self, len: usize) -> Result<(), Self::Error> {
        self.write_map_header(len);
        Ok(())
    }

    fn begin_map_value(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn end_map(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn begin_new_fun(&mut self, header: NewFunHeader, num_free: usize) -> Result<(), Self::Error> {
        self.enc.push_u8(TAG_NEW_FUN_EXT);
        let body_start = self.enc.out.len();
        self.enc.push_u32_be(0);
        self.enc.push_u8(header.arity);
        self.enc.push_bytes(&header.uniq);
        self.enc.push_u32_be(header.index);
        self.enc.push_u32_be(num_free as u32);
        self.enc.write_atom(&header.module);
        self.enc.write_integer_field(header.old_index);
        self.enc.write_integer_field(header.old_uniq);
        self.write_pid(&header.pid);
        self.new_fun_starts.push(body_start);
        Ok(())
    }

    fn end_new_fun(&mut self) -> Result<(), Self::Error> {
        if let Some(body_start) = self.new_fun_starts.pop() {
            self.enc.patch_new_fun_size(body_start);
        }
        Ok(())
    }

    fn begin_native_record(
        &mut self,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: &[Atom],
    ) -> Result<(), Self::Error> {
        self.write_native_record_header(&module, &name, is_exported, field_names);
        Ok(())
    }

    fn begin_native_record_field(&mut self, _name: Atom) -> Result<(), Self::Error> {
        Ok(())
    }

    fn end_native_record(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_with_prefix, encode_with_prefix};
    use alloc::vec;

    // An out-of-range bit count panics before any header byte is
    // appended, in every build profile, and the caller's buffer stays
    // untouched.
    #[test]
    fn bit_binary_out_of_range_count_panics_without_output() {
        let mut out = alloc::vec::Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            EtfSink::new(&mut out).write_bit_binary(&alloc::vec![0], 9);
        }));
        assert!(result.is_err(), "bits_in_last_byte 9 must be rejected");
        assert!(
            out.is_empty(),
            "the rejected write must leave the output untouched, got {out:?}"
        );
    }

    struct CountVisitor {
        leaves: usize,
        compounds: usize,
    }

    impl EtfVisitor for CountVisitor {
        type Error = DecodeError;

        fn visit_small_integer(&mut self, _: u8) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_integer(&mut self, _: i32) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_big_int(&mut self, _: Sign, _: &[u8]) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_float(&mut self, _: EtfFloat) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_atom(&mut self, _: Atom) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_nil(&mut self) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_binary(&mut self, _: &[u8]) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_bit_binary(&mut self, _: &[u8], _: u8) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_string_bytes(&mut self, _: &[u8]) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_pid(&mut self, _: Pid) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_port(&mut self, _: Port) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_reference(&mut self, _: Ref) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn visit_export(&mut self, _: Atom, _: Atom, _: u8) -> Result<(), Self::Error> {
            self.leaves += 1;
            Ok(())
        }
        fn begin_tuple(&mut self, _: usize) -> Result<(), Self::Error> {
            self.compounds += 1;
            Ok(())
        }
        fn end_tuple(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn begin_list(&mut self, _: usize) -> Result<(), Self::Error> {
            self.compounds += 1;
            Ok(())
        }
        fn begin_list_tail(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn end_list(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn begin_map(&mut self, _: usize) -> Result<(), Self::Error> {
            self.compounds += 1;
            Ok(())
        }
        fn begin_map_value(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn end_map(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn begin_new_fun(&mut self, _: NewFunHeader, _: usize) -> Result<(), Self::Error> {
            self.compounds += 1;
            Ok(())
        }
        fn end_new_fun(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn begin_native_record(
            &mut self,
            _: Atom,
            _: Atom,
            _: bool,
            _: &[Atom],
        ) -> Result<(), Self::Error> {
            self.compounds += 1;
            Ok(())
        }
        fn begin_native_record_field(&mut self, _: Atom) -> Result<(), Self::Error> {
            Ok(())
        }
        fn end_native_record(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[test]
    fn visitor_and_sink_preserve_the_native_record_field_name_block() {
        use crate::{NativeRecord, Term};
        let record = Term::native_record(NativeRecord {
            module: Atom::known("sample"),
            name: Atom::known("record"),
            is_exported: true,
            fields: vec![
                (Atom::known("alpha"), Term::SmallInteger(1)),
                (Atom::known("beta"), Term::Binary(vec![2])),
            ],
        });
        let encoded = encode_with_prefix(&record);
        let mut out = Vec::new();
        let mut sink = EtfSink::new(&mut out);
        sink.write_version();
        visit_with_prefix(&encoded, &mut sink).unwrap();
        assert_eq!(out, encoded);
        assert_eq!(decode_with_prefix(&out).unwrap(), record);
    }

    #[test]
    fn failed_visits_can_discard_partial_sink_output_and_resume_with_a_new_sink() {
        use crate::{NewFun, Term};
        let closure = Term::new_fun(NewFun {
            size: 0,
            arity: 0,
            uniq: [0; 16],
            index: 0,
            module: Atom::known("sample"),
            old_index: 0,
            old_uniq: 0,
            pid: Pid::new(Atom::known("nonode@nohost"), 1, 0, 0),
            free_vars: vec![Term::Nil],
        });
        let mut truncated = encode_with_prefix(&closure);
        truncated.pop();
        let mut out = vec![131];
        let checkpoint = out.len();

        let mut sink = EtfSink::new(&mut out);
        assert_eq!(
            visit_with_prefix(&truncated, &mut sink),
            Err(DecodeError::Truncated)
        );
        assert_eq!(sink.new_fun_starts.len(), 1);
        out.truncate(checkpoint);

        let mut sink = EtfSink::new(&mut out);
        assert_eq!(
            visit_with_prefix(&[131, 106, 0], &mut sink),
            Err(DecodeError::TrailingBytes(1))
        );
        assert_eq!(out, [131, 106]);
        out.truncate(checkpoint);

        visit_with_prefix(&[131, 97, 42], &mut EtfSink::new(&mut out)).unwrap();
        assert_eq!(decode_with_prefix(&out), Ok(Term::SmallInteger(42)));
    }

    #[test]
    fn visitor_and_sink_roundtrip_nested_terms_without_ast() {
        use crate::Term;
        let term = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Map(vec![(
                Term::Binary(b"key".to_vec()),
                Term::List {
                    elements: vec![Term::SmallInteger(1), Term::Integer(999)],
                    tail: alloc::boxed::Box::new(Term::Nil),
                },
            )]),
        ]);
        let encoded = encode_with_prefix(&term);

        let mut counter = CountVisitor {
            leaves: 0,
            compounds: 0,
        };
        visit_with_prefix(&encoded, &mut counter).expect("visit succeeds");
        assert_eq!(counter.compounds, 3);
        assert_eq!(counter.leaves, 5);

        let mut out = Vec::new();
        {
            let mut sink = EtfSink::new(&mut out);
            sink.write_version();
            let rem = visit_term(&encoded[1..], &mut sink).expect("stream copy succeeds");
            assert!(rem.is_empty());
        }
        assert_eq!(decode_with_prefix(&out).unwrap(), term);
    }
}
