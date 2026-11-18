//! Selected process-owned jiffy continuations.
//!
//! Every process value remains in the scheduler's yielding root slab. The
//! continuations retain only opaque root identities, JSON bytes, scalar
//! options, and parser state.

use std::io::Write as _;

use crate::parser::{
    ArenaEvent, ArenaScalar, ArenaStep, Event, Failure, Parser, Scalar, Step, StringSlice,
};
use dreamvm_bif_traits::{
    BifArgs, NativeCall, NativeOutcome, NativeYoungCursorContext, NativeYoungCursorFallback,
    NativeYoungCursorOutcome, NativeYoungCursorWriter,
};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotRole,
    YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{OwnedBinaryBytes, RegionSetNumber};
use num_bigint::BigInt as NumBigInt;

const DEFAULT_BYTES_PER_RED: u32 = 10;
const REDUCTIONS_PER_SLICE: usize = 4_000;

/// Write a float in jiffy's bundled Ryu layout: shortest round-trip digits
/// that always carry a decimal point or exponent, with `-0.0` written as `0.0`.
fn write_float(out: &mut Vec<u8>, value: f64) -> std::io::Result<()> {
    let value = if value == 0.0 { 0.0 } else { value };
    out.write_all(dreamvm_term::format_float(value).as_bytes())
}

/// Format machine integers without allocating a BigInt or entering fmt.
fn write_small_integer(out: &mut Vec<u8>, value: i64) -> std::io::Result<()> {
    let mut digits = [0u8; 20];
    let mut offset = digits.len();
    let mut magnitude = value.unsigned_abs();
    loop {
        offset -= 1;
        digits[offset] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    if value < 0 {
        offset -= 1;
        digits[offset] = b'-';
    }
    out.write_all(&digits[offset..])
}

/// Copy the bytes of the binary held in `root`.
fn binary_bytes(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<Vec<u8>, YieldingResumeFailure> {
    let len = context
        .binary_len(root)?
        .ok_or(YieldingResumeFailure::Projection)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| YieldingResumeFailure::Allocation)?;
    bytes.resize(len, 0);
    if !context.copy_binary_window(root, 0, &mut bytes)? {
        return Err(YieldingResumeFailure::Projection);
    }
    Ok(bytes)
}

fn try_clone_bytes(bytes: &[u8]) -> Result<Vec<u8>, YieldingResumeFailure> {
    let mut retained = Vec::new();
    retained
        .try_reserve_exact(bytes.len())
        .map_err(|_| YieldingResumeFailure::Allocation)?;
    retained.extend_from_slice(bytes);
    Ok(retained)
}

#[derive(Clone, Copy)]
enum Operation {
    Encode,
    Decode,
}

struct JiffySeed {
    operation: Operation,
    options_argument: Option<usize>,
}

impl JiffySeed {
    fn start(operation: Operation, options_argument: Option<usize>) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            options_argument,
        })
    }
}

impl YieldingBifSeed for JiffySeed {
    fn root_seed_count(&self) -> usize {
        1 + usize::from(self.options_argument.is_some()) + 2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match (self.options_argument, index) {
            (_, 0) => Some(YieldingRootSeed::Argument(0)),
            (Some(argument), 1) => Some(YieldingRootSeed::Argument(argument)),
            (Some(_), 2 | 3) | (None, 1 | 2) => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !snapshots.is_empty() || roots.len() != self.root_seed_count() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let input = roots[0];
        let (options, nil_factory, null_term) = if self.options_argument.is_some() {
            (Some(roots[1]), roots[2], roots[3])
        } else {
            (None, roots[1], roots[2])
        };
        Ok(match self.operation {
            Operation::Encode => Box::new(EncodeContinuation::new(
                input,
                options,
                nil_factory,
                null_term,
            )),
            Operation::Decode => Box::new(DecodeContinuation::new(
                input,
                options,
                nil_factory,
                null_term,
            )),
        })
    }
}

#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "encode",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_encode_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_encode(call, args, false) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(JiffySeed::start(Operation::Encode, None))
}

#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "encode",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_encode2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_encode(call, args, true) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(JiffySeed::start(Operation::Encode, Some(1)))
}

#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "decode",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_decode_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_decode(call, args, false) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(JiffySeed::start(Operation::Decode, None))
}

#[dreamvm_bif_macro::bif(
    module = "jiffy",
    name = "decode",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn bif_decode2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_decode(call, args, true) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(JiffySeed::start(Operation::Decode, Some(1)))
}

// Complete at most one byte-bounded jiffy slice synchronously. Its reduction
// receipt may exhaust the caller's turn, leaving preemption to the dispatcher.
const FAST_SLICE_BYTES_MAX: usize = DEFAULT_BYTES_PER_RED as usize * REDUCTIONS_PER_SLICE;
const FAST_ENCODE_MAX_NODES: usize = 8_192;
const FAST_ENCODE_MAX_DEPTH: usize = 128;
const FAST_OPTIONS_LIMIT: usize = 32;

fn write_json_string(out: &mut Vec<u8>, options: &EncodeOptions, bytes: &[u8]) -> Result<(), ()> {
    if bytes.iter().all(|byte| {
        (0x20..=0x7e).contains(byte)
            && *byte != b'"'
            && *byte != b'\\'
            && (!options.escape_forward_slashes || *byte != b'/')
    }) {
        out.push(b'"');
        out.extend_from_slice(bytes);
        out.push(b'"');
        return Ok(());
    }
    let text = if options.force_utf8 {
        String::from_utf8_lossy(bytes)
    } else {
        std::borrow::Cow::Borrowed(std::str::from_utf8(bytes).map_err(|_| ())?)
    };
    out.push(b'"');
    for character in text.chars() {
        match character {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br#"\\"#),
            '/' if options.escape_forward_slashes => out.extend_from_slice(br#"\/"#),
            '\u{08}' => out.extend_from_slice(br#"\b"#),
            '\u{0c}' => out.extend_from_slice(br#"\f"#),
            '\n' => out.extend_from_slice(br#"\n"#),
            '\r' => out.extend_from_slice(br#"\r"#),
            '\t' => out.extend_from_slice(br#"\t"#),
            value if value < '\u{20}' || (options.uescape && !value.is_ascii()) => {
                for unit in value.encode_utf16(&mut [0; 2]) {
                    write!(out, "\\u{unit:04x}").expect("writing to Vec cannot fail");
                }
            }
            value => {
                let mut buffer = [0; 4];
                out.extend_from_slice(value.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    out.push(b'"');
    Ok(())
}

fn push_fast_indent(out: &mut Vec<u8>, indent: usize) {
    out.resize(out.len().saturating_add(indent * 2), b' ');
}

fn push_fast_member_prefix(out: &mut Vec<u8>, options: &EncodeOptions, indent: usize, comma: bool) {
    if comma {
        out.push(b',');
    }
    if options.pretty {
        out.push(b'\n');
        push_fast_indent(out, indent + 1);
    }
}

fn push_fast_close(out: &mut Vec<u8>, options: &EncodeOptions, indent: usize, close: u8) {
    if options.pretty {
        out.push(b'\n');
        push_fast_indent(out, indent);
    }
    out.push(close);
}

fn parse_fast_encode_options(args: BifArgs<'_>) -> Option<EncodeOptions> {
    use dreamvm_bif_traits::{RegionSetListVisit, TermRefListItem};

    let mut options = EncodeOptions::default();
    let mut invalid = false;
    let visit = args
        .with_term_ref(1, |list| {
            list.visit_list(FAST_OPTIONS_LIMIT, |item| match item {
                TermRefListItem::Element(opt) => {
                    if let Ok(Some(atom)) = opt.as_atom() {
                        match atom.as_str() {
                            "uescape" => options.uescape = true,
                            "pretty" => options.pretty = true,
                            "force_utf8" => options.force_utf8 = true,
                            "use_nil" => options.use_nil = true,
                            "escape_forward_slashes" => options.escape_forward_slashes = true,
                            _ => {
                                invalid = true;
                                return false;
                            }
                        }
                        return true;
                    }
                    let ok = opt
                        .with_tuple(|tuple| {
                            if tuple.arity() != 2 {
                                return Ok(false);
                            }
                            let Some(name) = tuple.with_element(0, |el| el.as_atom())?? else {
                                return Ok(false);
                            };
                            if !matches!(name.as_str(), "bytes_per_red" | "bytes_per_iter") {
                                return Ok(false);
                            }
                            let Some(count) = tuple.with_element(1, |el| {
                                el.as_small().and_then(|v| u32::try_from(v).ok())
                            })?
                            else {
                                return Ok(false);
                            };
                            options.bytes_per_red = bytes_per_red(name.as_str(), count);
                            Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(true)
                        })
                        .ok()
                        .flatten()
                        .and_then(Result::ok)
                        .unwrap_or(false);
                    if !ok {
                        invalid = true;
                    }
                    ok
                }
                TermRefListItem::ImproperTail(_) => {
                    invalid = true;
                    false
                }
            })
        })
        .ok()?
        .ok()?;
    if invalid || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return None;
    }
    Some(options)
}

const FAST_ENCODE_CACHE_CAPACITY: usize = 32;
const FAST_ENCODE_CACHE_SLOTS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FastEncodedContext {
    // Quoted binaries have identical spelling as keys and values.
    Text,
    Value(usize),
    Member(usize),
}

struct FastEncodedRange {
    source: dreamvm_term::RegionSetEtfEncodeValue,
    context: FastEncodedContext,
    range: core::ops::Range<usize>,
}

struct FastEncodeState<'a> {
    options: &'a EncodeOptions,
    byte_limit: usize,
    nodes: usize,
    out: Vec<u8>,
    cache: [Option<FastEncodedRange>; FAST_ENCODE_CACHE_SLOTS],
    cache_len: usize,
}

impl FastEncodeState<'_> {
    #[inline(always)]
    fn copy_cached(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
        context: FastEncodedContext,
    ) -> Result<bool, ()> {
        let Some(hash) = value.storage_identity_hash() else {
            return Ok(false);
        };
        let mut slot = hash & (FAST_ENCODE_CACHE_SLOTS - 1);
        // At most half the table is occupied, and entries are never deleted
        // within a read. An empty slot therefore terminates every miss.
        while let Some(entry) = &self.cache[slot] {
            let compatible = entry.context == context
                || matches!(
                    (entry.context, context),
                    (FastEncodedContext::Text, FastEncodedContext::Value(_))
                );
            if compatible && reader.etf_encode_same_word(&entry.source, value) {
                if self.out.len().saturating_add(entry.range.len()) > self.byte_limit {
                    return Err(());
                }
                self.out.extend_from_within(entry.range.clone());
                return Ok(true);
            }
            slot = (slot + 1) & (FAST_ENCODE_CACHE_SLOTS - 1);
        }
        Ok(false)
    }

    fn remember(
        &mut self,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
        context: FastEncodedContext,
        start: usize,
    ) {
        if self.cache_len < FAST_ENCODE_CACHE_CAPACITY
            && self.out.len() - start <= 256
            && let Some(hash) = value.storage_identity_hash()
            && let Ok(source) = value.try_clone()
        {
            let mut slot = hash & (FAST_ENCODE_CACHE_SLOTS - 1);
            while self.cache[slot].is_some() {
                slot = (slot + 1) & (FAST_ENCODE_CACHE_SLOTS - 1);
            }
            self.cache[slot] = Some(FastEncodedRange {
                source,
                context,
                range: start..self.out.len(),
            });
            self.cache_len += 1;
        }
    }

    fn bump(&mut self) -> Result<(), ()> {
        self.nodes += 1;
        if self.nodes > FAST_ENCODE_MAX_NODES || self.out.len() > self.byte_limit {
            Err(())
        } else {
            Ok(())
        }
    }

    fn check_bytes(&self) -> Result<(), ()> {
        if self.out.len() > self.byte_limit {
            Err(())
        } else {
            Ok(())
        }
    }

    fn write_key(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        key: &dreamvm_term::RegionSetEtfEncodeValue,
    ) -> Result<(), ()> {
        use dreamvm_term::RegionSetTermReadStep as ReadStep;
        self.bump()?;
        if self.copy_cached(reader, key, FastEncodedContext::Text)? {
            return Ok(());
        }
        match reader.read_step(key).map_err(|_| ())? {
            ReadStep::Small(value) => {
                self.out.push(b'"');
                write_small_integer(&mut self.out, value).expect("writing to Vec cannot fail");
                self.out.push(b'"');
            }
            ReadStep::Float(value) => {
                self.out.push(b'"');
                write_float(&mut self.out, value).expect("writing to Vec cannot fail");
                self.out.push(b'"');
            }
            ReadStep::BigInt => {
                self.out.push(b'"');
                self.write_bigint(reader, key)?;
                self.out.push(b'"');
            }
            ReadStep::Atom(atom) => {
                write_json_string(&mut self.out, self.options, atom.as_str().as_bytes())?
            }
            ReadStep::Binary => self.write_binary(reader, key, true)?,
            _ => return Err(()),
        }
        self.check_bytes()
    }

    fn write_member(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        member: &dreamvm_term::RegionSetEtfEncodeValue,
        indent: usize,
        depth: usize,
    ) -> Result<(), ()> {
        self.bump()?;
        let context = FastEncodedContext::Member(if self.options.pretty { indent } else { 0 });
        if self.copy_cached(reader, member, context)? {
            return Ok(());
        }
        let start = self.out.len();
        let (key, value) = reader
            .etf_encode_tuple_pair(member)
            .map_err(|_| ())?
            .ok_or(())?;
        self.write_key(reader, &key)?;
        self.out
            .extend_from_slice(if self.options.pretty { b" : " } else { b":" });
        self.write_loan_value(reader, &value, indent + 1, depth + 1)?;
        self.remember(member, context, start);
        Ok(())
    }

    fn write_bigint(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
    ) -> Result<(), ()> {
        let (sign, limbs) = reader
            .etf_encode_bigint_header(value)
            .map_err(|_| ())?
            .ok_or(())?;
        let len = limbs
            .checked_mul(8)
            .filter(|len| *len <= self.byte_limit)
            .ok_or(())?;
        let mut magnitude = Vec::new();
        magnitude.try_reserve_exact(len).map_err(|_| ())?;
        for index in 0..limbs {
            let limb = reader
                .etf_encode_bigint_limb(value, index)
                .map_err(|_| ())?
                .ok_or(())?;
            magnitude.extend_from_slice(&limb.to_le_bytes());
        }
        let sign = if sign == dreamvm_term::FragmentBigIntSign::Negative {
            num_bigint::Sign::Minus
        } else {
            num_bigint::Sign::Plus
        };
        write!(self.out, "{}", NumBigInt::from_bytes_le(sign, &magnitude))
            .expect("writing to Vec cannot fail");
        self.check_bytes()
    }

    fn write_binary(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
        quoted: bool,
    ) -> Result<(), ()> {
        let start = self.out.len();
        reader
            .with_etf_encode_aligned_binary_bytes(value, |bytes| {
                if self.out.len().saturating_add(bytes.len()) > self.byte_limit {
                    return Err(());
                }
                if quoted {
                    write_json_string(&mut self.out, self.options, bytes)
                } else {
                    self.out.extend_from_slice(bytes);
                    Ok(())
                }
            })
            .map_err(|_| ())?
            .ok_or(())??;
        self.check_bytes()?;
        if quoted {
            self.remember(value, FastEncodedContext::Text, start);
        }
        Ok(())
    }

    fn write_iodata(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
        depth: usize,
    ) -> Result<(), ()> {
        use dreamvm_term::RegionSetTermReadStep as ReadStep;
        if depth > FAST_ENCODE_MAX_DEPTH {
            return Err(());
        }
        self.bump()?;
        match reader.read_step(value).map_err(|_| ())? {
            ReadStep::Nil => Ok(()),
            ReadStep::Binary => self.write_binary(reader, value, false),
            ReadStep::ListCell => {
                let mut cursor = value.try_clone().map_err(|_| ())?;
                while let Some((head, tail, byte)) =
                    reader.etf_encode_list_cell(&cursor, true).map_err(|_| ())?
                {
                    if let Some(byte) = byte {
                        self.bump()?;
                        self.out.push(byte);
                        self.check_bytes()?;
                    } else {
                        self.write_iodata(reader, &head, depth + 1)?;
                    }
                    cursor = tail;
                }
                match reader.read_step(&cursor).map_err(|_| ())? {
                    ReadStep::Nil => Ok(()),
                    ReadStep::Binary => self.write_binary(reader, &cursor, false),
                    _ => Err(()),
                }
            }
            _ => Err(()),
        }
    }

    fn write_value(
        &mut self,
        term: dreamvm_bif_traits::TermRef<'_>,
        indent: usize,
        depth: usize,
    ) -> Result<(), ()> {
        term.with_joined(|term| {
            term.with_etf_encode_reader(|reader, value| {
                let result = self.write_loan_value(reader, &value, indent, depth);
                // Cached coordinates remain inside their original immutable
                // fence, before result installation can collect this heap.
                self.cache.fill_with(|| None);
                self.cache_len = 0;
                result
            })
            .map_err(|_| ())?
        })
    }

    fn write_loan_value(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        value: &dreamvm_term::RegionSetEtfEncodeValue,
        indent: usize,
        depth: usize,
    ) -> Result<(), ()> {
        use dreamvm_term::RegionSetTermReadStep as ReadStep;
        if depth > FAST_ENCODE_MAX_DEPTH {
            return Err(());
        }
        self.bump()?;
        let cache_indent = if self.options.pretty { indent } else { 0 };
        if self.copy_cached(reader, value, FastEncodedContext::Value(cache_indent))? {
            return Ok(());
        }
        let step = reader.read_step(value).map_err(|_| ())?;
        let cache_compound = matches!(step, ReadStep::ListCell | ReadStep::UnaryTuple(_));
        let start = self.out.len();
        match step {
            ReadStep::Small(value) => {
                write_small_integer(&mut self.out, value).expect("writing to Vec cannot fail");
            }
            ReadStep::Float(value) => {
                write_float(&mut self.out, value).expect("writing to Vec cannot fail");
            }
            ReadStep::BigInt => self.write_bigint(reader, value)?,
            ReadStep::Atom(atom) => match atom.as_str() {
                "true" | "false" | "null" => self.out.extend_from_slice(atom.as_str().as_bytes()),
                "nil" if self.options.use_nil => self.out.extend_from_slice(b"null"),
                other => write_json_string(&mut self.out, self.options, other.as_bytes())?,
            },
            ReadStep::Binary => self.write_binary(reader, value, true)?,
            ReadStep::Nil => self.out.extend_from_slice(b"[]"),
            ReadStep::ListCell => {
                self.out.push(b'[');
                if self.options.pretty {
                    self.out.push(b'\n');
                    push_fast_indent(&mut self.out, indent + 1);
                }
                let mut first = true;
                let mut failed = false;
                reader
                    .etf_encode_visit_list_cells(value, |head| {
                        if !first {
                            self.out.push(b',');
                            if self.options.pretty {
                                self.out.push(b'\n');
                                push_fast_indent(&mut self.out, indent + 1);
                            }
                        }
                        first = false;
                        failed = self
                            .write_loan_value(reader, &head, indent + 1, depth + 1)
                            .is_err();
                        !failed
                    })
                    .map_err(|_| ())?;
                if failed {
                    return Err(());
                }
                // Jiffy ignores an array's improper tail.
                push_fast_close(&mut self.out, self.options, indent, b']');
            }
            ReadStep::UnaryTuple(members) => {
                self.out.push(b'{');
                let mut first = true;
                let mut failed = false;
                let proper = reader
                    .etf_encode_visit_list_cells(&members, |member| {
                        push_fast_member_prefix(&mut self.out, self.options, indent, !first);
                        first = false;
                        failed = self.write_member(reader, &member, indent, depth).is_err();
                        !failed
                    })
                    .map_err(|_| ())?;
                if failed || !proper {
                    return Err(());
                }
                push_fast_close(&mut self.out, self.options, indent, b'}');
            }
            ReadStep::Tuple { arity: 2 } => {
                let tag = reader
                    .etf_encode_tuple_child_fast(value, 0)
                    .map_err(|_| ())?;
                if !matches!(reader.read_step(&tag), Ok(ReadStep::Atom(atom)) if atom.as_str() == "json")
                {
                    return Err(());
                }
                let payload = reader
                    .etf_encode_tuple_child_fast(value, 1)
                    .map_err(|_| ())?;
                self.write_iodata(reader, &payload, depth + 1)?;
            }
            ReadStep::FlatMap { pairs } if pairs <= 32 => {
                self.out.push(b'{');
                let mut cursor = dreamvm_term::RegionSetEtfEncodeMapCursor::default();
                for index in 0..pairs {
                    let (key, val) = reader
                        .etf_encode_flat_map_next(value, &mut cursor)
                        .map_err(|_| ())?
                        .ok_or(())?;
                    push_fast_member_prefix(&mut self.out, self.options, indent, index != 0);
                    self.write_key(reader, &key)?;
                    self.out
                        .extend_from_slice(if self.options.pretty { b" : " } else { b":" });
                    self.write_loan_value(reader, &val, indent + 1, depth + 1)?;
                }
                push_fast_close(&mut self.out, self.options, indent, b'}');
            }
            _ => return Err(()),
        }
        self.check_bytes()?;
        if cache_compound {
            self.remember(value, FastEncodedContext::Value(cache_indent), start);
        }
        Ok(())
    }
}

fn try_fast_encode<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_options: bool,
) -> Option<NativeOutcome<'call>> {
    let options = if has_options {
        parse_fast_encode_options(args)?
    } else {
        EncodeOptions::default()
    };
    let slice_bytes = (options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE);
    let byte_limit = FAST_SLICE_BYTES_MAX.min(slice_bytes);
    let mut out = Vec::new();
    out.try_reserve(4096.min(byte_limit)).ok()?;
    let mut state = FastEncodeState {
        options: &options,
        byte_limit,
        nodes: 0,
        out,
        cache: core::array::from_fn(|_| None),
        cache_len: 0,
    };
    let encoded = args
        .with_term_ref(0, |input| state.write_value(input, 0, 0))
        .ok()?;
    if encoded.is_err() {
        return None;
    }
    let reductions = slice_reductions(state.out.len(), options.bytes_per_red);
    let extra = reductions.saturating_sub(10);
    let outcome = call.return_binary(args, state.out).ok()?;
    if extra > 0 {
        call.charge_extra_reductions(extra);
    }
    Some(outcome)
}

struct FastDecodeOptions {
    return_maps: bool,
    return_trailer: bool,
    dedupe_keys: bool,
    bytes_per_red: u32,
    null_atom: erly_symbols::Atom,
}

impl Default for FastDecodeOptions {
    fn default() -> Self {
        Self {
            return_maps: false,
            return_trailer: false,
            dedupe_keys: false,
            bytes_per_red: DEFAULT_BYTES_PER_RED,
            null_atom: erly_symbols::Atom::known("null"),
        }
    }
}

fn parse_fast_decode_options(args: BifArgs<'_>) -> Option<FastDecodeOptions> {
    use dreamvm_bif_traits::{RegionSetListVisit, TermRefListItem};

    let mut options = FastDecodeOptions::default();
    let mut invalid = false;
    let visit = args
        .with_term_ref(1, |list| {
            list.visit_list(FAST_OPTIONS_LIMIT, |item| match item {
                TermRefListItem::Element(opt) => {
                    if let Ok(Some(atom)) = opt.as_atom() {
                        match atom.as_str() {
                            "return_maps" => options.return_maps = true,
                            "use_nil" => options.null_atom = erly_symbols::Atom::known("nil"),
                            "return_trailer" => options.return_trailer = true,
                            "dedupe_keys" => options.dedupe_keys = true,
                            "copy_strings" => {}
                            _ => {
                                invalid = true;
                                return false;
                            }
                        }
                        return true;
                    }
                    let ok = opt
                        .with_tuple(|tuple| {
                            if tuple.arity() != 2 {
                                return Ok(false);
                            }
                            let Some(name) = tuple.with_element(0, |el| el.as_atom())?? else {
                                return Ok(false);
                            };
                            match name.as_str() {
                                "bytes_per_red" | "bytes_per_iter" => {
                                    let Some(count) = tuple.with_element(1, |el| {
                                        el.as_small().and_then(|v| u32::try_from(v).ok())
                                    })?
                                    else {
                                        return Ok(false);
                                    };
                                    options.bytes_per_red = bytes_per_red(name.as_str(), count);
                                    Ok(true)
                                }
                                "null_term" => {
                                    let Some(atom) = tuple.with_element(1, |el| el.as_atom())??
                                    else {
                                        return Ok(false);
                                    };
                                    options.null_atom = atom;
                                    Ok(true)
                                }
                                _ => Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(false),
                            }
                        })
                        .ok()
                        .flatten()
                        .and_then(Result::ok)
                        .unwrap_or(false);
                    if !ok {
                        invalid = true;
                    }
                    ok
                }
                TermRefListItem::ImproperTail(_) => {
                    invalid = true;
                    false
                }
            })
        })
        .ok()?
        .ok()?;
    if invalid || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return None;
    }
    Some(options)
}

enum FastDecodeOp {
    Null,
    True,
    False,
    String(StringSlice),
    Int(i64),
    BigInt(StringSlice),
    Float(f64),
    CloseArray(usize),
    CloseMap {
        pairs: usize,
        keep: Option<Vec<bool>>,
    },
    CloseProplist {
        pairs: usize,
        keep: Option<Vec<bool>>,
    },
}

#[derive(Clone, Copy)]
struct FastFaultEntry {
    fault: Option<StringSlice>,
    key: Option<StringSlice>,
}

fn dedupe_map_keys_keep_last(
    faults: &[FastFaultEntry],
    arena: &[u8],
    pairs: usize,
) -> Option<Vec<bool>> {
    if pairs <= 16 {
        let mut keep: Option<Vec<bool>> = None;
        for later in (1..pairs).rev() {
            let Some(later_key) = faults[later * 2].key else {
                continue;
            };
            let later_bytes = later_key.as_bytes(arena);
            for earlier in 0..later {
                if let Some(earlier_key) = faults[earlier * 2].key
                    && earlier_key.as_bytes(arena) == later_bytes
                {
                    let flags = keep.get_or_insert_with(|| vec![true; pairs]);
                    flags[earlier] = false;
                }
            }
        }
        return keep;
    }
    let mut seen = std::collections::HashSet::with_capacity(pairs);
    let mut keep = vec![false; pairs];
    let mut dropped = false;
    for pair in (0..pairs).rev() {
        let key = faults[pair * 2].key.expect("object pair has key");
        if seen.insert(key.as_bytes(arena)) {
            keep[pair] = true;
        } else {
            dropped = true;
        }
    }
    dropped.then_some(keep)
}

fn alloc_integer_in_cursor(
    cursor: &mut dreamvm_term::YoungCursor<'_>,
    negative: bool,
    digits: &[u8],
) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
    struct SingleIntSource<'a> {
        negative: bool,
        digits: &'a [u8],
    }
    impl dreamvm_term::YoungBuildSource for SingleIntSource<'_> {
        fn next(
            &mut self,
            _depth: u32,
        ) -> Result<dreamvm_term::YoungBuildEvent<'_>, dreamvm_term::YoungAllocError> {
            Ok(dreamvm_term::YoungBuildEvent::Integer {
                negative: self.negative,
                digits: self.digits,
            })
        }
    }
    cursor.build_from_source(&mut SingleIntSource { negative, digits })
}

fn alloc_map_in_cursor(
    ctx: &mut NativeYoungCursorContext<'_, '_>,
    slice: &[dreamvm_term::ExecutionWord],
    pairs: usize,
    keep: Option<&[bool]>,
) -> Result<dreamvm_term::ExecutionWord, dreamvm_term::YoungAllocError> {
    if pairs == 0 {
        return ctx.empty_map();
    }
    let kept_count = match keep {
        None => pairs,
        Some(flags) => (0..pairs)
            .filter(|&i| flags.get(i).copied().unwrap_or(true))
            .count(),
    };
    if kept_count == 0 {
        return ctx.empty_map();
    }
    struct SliceMapSource<'a> {
        slice: &'a [dreamvm_term::ExecutionWord],
        keep: Option<&'a [bool]>,
        pairs: usize,
        kept_count: usize,
        index: usize,
        emitting_value: bool,
        started: bool,
    }
    impl dreamvm_term::YoungBuildSource for SliceMapSource<'_> {
        fn next(
            &mut self,
            _depth: u32,
        ) -> Result<dreamvm_term::YoungBuildEvent<'_>, dreamvm_term::YoungAllocError> {
            if !self.started {
                self.started = true;
                return Ok(dreamvm_term::YoungBuildEvent::Map(self.kept_count));
            }
            while self.index < self.pairs {
                let kept = self
                    .keep
                    .is_none_or(|flags| flags.get(self.index).copied().unwrap_or(true));
                if !kept {
                    self.index += 1;
                    continue;
                }
                if !self.emitting_value {
                    self.emitting_value = true;
                    return Ok(dreamvm_term::YoungBuildEvent::Word(
                        self.slice[self.index * 2],
                    ));
                }
                let val = self.slice[self.index * 2 + 1];
                self.emitting_value = false;
                self.index += 1;
                return Ok(dreamvm_term::YoungBuildEvent::Word(val));
            }
            Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm.into())
        }
    }
    ctx.cursor.build_from_source(&mut SliceMapSource {
        slice,
        keep,
        pairs,
        kept_count,
        index: 0,
        emitting_value: false,
        started: false,
    })
}

// Postfix operations describe whole subtrees. Omit discarded duplicate
// members before constructing a plan, whose nodes must all be reachable.
fn retained_decode_ops(
    ops: &[FastDecodeOp],
) -> Result<Vec<bool>, dreamvm_term::RegionSetTermBuildRejection> {
    use dreamvm_term::RegionSetTermBuildRejection as Rejection;
    let mut starts = Vec::new();
    let mut roots = Vec::new();
    let mut retained = Vec::new();
    starts
        .try_reserve_exact(ops.len())
        .map_err(|_| Rejection::Allocation)?;
    roots
        .try_reserve_exact(ops.len())
        .map_err(|_| Rejection::Allocation)?;
    retained
        .try_reserve_exact(ops.len())
        .map_err(|_| Rejection::Allocation)?;
    retained.resize(ops.len(), true);
    for (index, op) in ops.iter().enumerate() {
        let children = match op {
            FastDecodeOp::CloseArray(len) => *len,
            FastDecodeOp::CloseMap { pairs, .. } | FastDecodeOp::CloseProplist { pairs, .. } => {
                pairs.checked_mul(2).ok_or(Rejection::Capacity)?
            }
            _ => 0,
        };
        let remaining = roots
            .len()
            .checked_sub(children)
            .ok_or(Rejection::InvalidBuiltTerm)?;
        let start = if children == 0 {
            index
        } else {
            starts[roots[remaining]]
        };
        roots.truncate(remaining);
        roots.push(index);
        starts.push(start);
    }
    if roots.len() != 1 {
        return Err(Rejection::InvalidBuiltTerm);
    }
    for (index, op) in ops.iter().enumerate().rev() {
        if !retained[index] {
            continue;
        }
        if let FastDecodeOp::CloseMap {
            pairs,
            keep: Some(keep),
        }
        | FastDecodeOp::CloseProplist {
            pairs,
            keep: Some(keep),
        } = op
        {
            let mut end = index;
            for pair in (0..*pairs).rev() {
                let value = end.checked_sub(1).ok_or(Rejection::InvalidBuiltTerm)?;
                let key = starts[value]
                    .checked_sub(1)
                    .ok_or(Rejection::InvalidBuiltTerm)?;
                let start = starts[key];
                if !keep.get(pair).copied().unwrap_or(true) {
                    retained[start..end].fill(false);
                }
                end = start;
            }
        }
    }
    Ok(retained)
}

struct JiffyDecodeYoungWriter {
    ops: Vec<FastDecodeOp>,
    arena: Vec<u8>,
    trailer: Vec<u8>,
    null_atom: erly_symbols::Atom,
    with_trailer: bool,
    extra_reductions: u32,
    min_direct_words: usize,
    cold_slots: usize,
    inline_binary_count: usize,
    inline_binary_words: usize,
}

impl NativeYoungCursorWriter for JiffyDecodeYoungWriter {
    fn capacity_hint(&self) -> (usize, usize) {
        (self.min_direct_words, self.cold_slots)
    }

    fn write(
        &mut self,
        ctx: &mut NativeYoungCursorContext<'_, '_>,
    ) -> Result<NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_term::{ExecutionWord, RegionSetTermBuildRejection};

        let null_word = ctx.atom(self.null_atom.as_str())?;
        let mut true_word: Option<ExecutionWord> = None;
        let mut false_word: Option<ExecutionWord> = None;

        // Dense string documents share one admission and accounting update.
        // The same word buffer retains their coordinates below the value stack.
        let grouped_binaries = self.inline_binary_count >= 8;
        let stack_base = if grouped_binaries {
            self.inline_binary_count
        } else {
            0
        };
        let word_capacity = stack_base
            .checked_add(self.ops.len())
            .ok_or(RegionSetTermBuildRejection::Allocation)?;
        let mut stack: Vec<ExecutionWord> = Vec::new();
        stack
            .try_reserve_exact(word_capacity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if grouped_binaries {
            ctx.cursor.alloc_inline_binaries_into(
                self.inline_binary_count,
                self.inline_binary_words,
                self.ops.iter().filter_map(|op| match op {
                    FastDecodeOp::String(slice) if slice.len <= 64 => {
                        Some(slice.as_bytes(&self.arena))
                    }
                    _ => None,
                }),
                &mut stack,
            )?;
        }
        let mut inline_index = 0;
        for op in &self.ops {
            match op {
                FastDecodeOp::Null => stack.push(null_word),
                FastDecodeOp::True => {
                    let w = match true_word {
                        Some(w) => w,
                        None => {
                            let w = ctx.atom("true")?;
                            true_word = Some(w);
                            w
                        }
                    };
                    stack.push(w);
                }
                FastDecodeOp::False => {
                    let w = match false_word {
                        Some(w) => w,
                        None => {
                            let w = ctx.atom("false")?;
                            false_word = Some(w);
                            w
                        }
                    };
                    stack.push(w);
                }
                FastDecodeOp::String(slice) => {
                    let w = if grouped_binaries && slice.len <= 64 {
                        let word = stack
                            .get(inline_index)
                            .filter(|_| inline_index < stack_base)
                            .copied()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        inline_index += 1;
                        word
                    } else {
                        ctx.cursor.alloc_heap_binary(slice.as_bytes(&self.arena))?
                    };
                    stack.push(w);
                }
                FastDecodeOp::Int(value) => {
                    let value = *value;
                    let w = if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX)
                        .contains(&value)
                    {
                        ctx.cursor.small(value)?
                    } else {
                        let mag = value.unsigned_abs().to_le_bytes();
                        alloc_integer_in_cursor(ctx.cursor, value < 0, &mag)?
                    };
                    stack.push(w);
                }
                FastDecodeOp::BigInt(slice) => {
                    let value = NumBigInt::parse_bytes(slice.as_bytes(&self.arena), 10)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let (sign, digits) = value.to_bytes_le();
                    let w = alloc_integer_in_cursor(
                        ctx.cursor,
                        sign == num_bigint::Sign::Minus,
                        &digits,
                    )?;
                    stack.push(w);
                }
                FastDecodeOp::Float(value) => {
                    let w = ctx.cursor.alloc_float(*value)?;
                    stack.push(w);
                }
                FastDecodeOp::CloseArray(len) => {
                    let len = *len;
                    let start = stack
                        .len()
                        .checked_sub(len)
                        .filter(|&start| start >= stack_base)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let tail = ctx.cursor.alloc_list_from_slice(&stack[start..])?;
                    stack.truncate(start);
                    stack.push(tail);
                }
                FastDecodeOp::CloseMap { pairs, keep } => {
                    let pairs = *pairs;
                    let consumed = pairs.saturating_mul(2);
                    let start = stack
                        .len()
                        .checked_sub(consumed)
                        .filter(|&start| start >= stack_base)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let map = alloc_map_in_cursor(ctx, &stack[start..], pairs, keep.as_deref())?;
                    stack.truncate(start);
                    stack.push(map);
                }
                FastDecodeOp::CloseProplist { pairs, keep } => {
                    let pairs = *pairs;
                    let consumed = pairs.saturating_mul(2);
                    let start = stack
                        .len()
                        .checked_sub(consumed)
                        .filter(|&start| start >= stack_base)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let list = if keep.is_none() {
                        ctx.cursor
                            .alloc_tuple_list_from_fields(2, &stack[start..])?
                    } else {
                        let mut list = ctx.nil;
                        for (index, entry) in
                            stack[start..].as_chunks::<2>().0.iter().enumerate().rev()
                        {
                            if keep
                                .as_deref()
                                .is_none_or(|flags| flags.get(index).copied().unwrap_or(true))
                            {
                                let pair =
                                    ctx.cursor.alloc_tuple_from_slice(&[entry[0], entry[1]])?;
                                list = ctx.cursor.alloc_cons(pair, list)?;
                            }
                        }
                        list
                    };
                    stack.truncate(start);
                    let obj = ctx.cursor.alloc_tuple_from_slice(&[list])?;
                    stack.push(obj);
                }
            }
        }
        if stack.len() != stack_base + 1 || inline_index != stack_base {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into());
        }
        let result = stack[stack_base];
        let final_word = if self.with_trailer {
            let tag = ctx.atom("has_trailer")?;
            let trailer_bin = ctx.cursor.alloc_heap_binary(&self.trailer)?;
            ctx.cursor
                .alloc_tuple_from_slice(&[tag, result, trailer_bin])?
        } else {
            result
        };
        Ok(NativeYoungCursorOutcome::Return {
            word: final_word,
            extra_reductions: self.extra_reductions,
        })
    }

    fn into_fallback(self: Box<Self>) -> NativeYoungCursorFallback {
        // Cursor rollback leaves the completed parse intact. Build its result
        // under the ordinary complete-root installer without parsing again.
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
            let retained = retained_decode_ops(&self.ops)?;
            let operation_count = self.ops.len();
            let largest_key_work = self
                .ops
                .iter()
                .filter_map(|op| match op {
                    // The pinned term API accepts only owned Vec payloads,
                    // even for inline binaries. Keep the completed arena until
                    // this canonical fallback consumes each retained string.
                    FastDecodeOp::String(slice) => Some(slice.len as usize + 2),
                    _ => None,
                })
                .max()
                .unwrap_or(2);
            let mut stack = Vec::new();
            for (index, op) in self.ops.into_iter().enumerate() {
                if !retained[index] {
                    continue;
                }
                match op {
                    FastDecodeOp::Null => stack.push(builder.atom(self.null_atom.clone())?),
                    FastDecodeOp::True => {
                        stack.push(builder.atom(erly_symbols::Atom::known("true"))?)
                    }
                    FastDecodeOp::False => {
                        stack.push(builder.atom(erly_symbols::Atom::known("false"))?)
                    }
                    FastDecodeOp::String(slice) => stack.push(builder.binary(
                        OwnedBinaryBytes::from_vec(slice.as_bytes(&self.arena).to_vec()),
                    )?),
                    FastDecodeOp::Int(value) => stack.push(builder.signed_integer(value)?),
                    FastDecodeOp::BigInt(slice) => {
                        let value = NumBigInt::parse_bytes(slice.as_bytes(&self.arena), 10)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        stack.push(builder.bigint(value)?)
                    }
                    FastDecodeOp::Float(value) => stack.push(builder.float(value)?),
                    FastDecodeOp::CloseArray(len) => {
                        let start = stack
                            .len()
                            .checked_sub(len)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut tail = builder.nil()?;
                        for &item in stack[start..].iter().rev() {
                            tail = builder.cons(item, tail)?;
                        }
                        stack.truncate(start);
                        stack.push(tail);
                    }
                    FastDecodeOp::CloseMap { pairs, keep } => {
                        let pairs = keep.as_deref().map_or(pairs, |flags| {
                            (0..pairs)
                                .filter(|&index| flags.get(index).copied().unwrap_or(true))
                                .count()
                        });
                        let start = stack
                            .len()
                            .checked_sub(pairs.saturating_mul(2))
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut entries = Vec::new();
                        entries
                            .try_reserve_exact(pairs)
                            .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                        for entry in stack[start..].as_chunks::<2>().0 {
                            entries.push((entry[0], entry[1]));
                        }
                        // Canonical plans bound comparisons by the product of
                        // key work, and census every earlier built value too.
                        let rounds = (pairs.max(1).ilog2() as usize).saturating_add(2);
                        let comparisons = pairs.saturating_mul(rounds);
                        let work = comparisons
                            .saturating_mul(largest_key_work.saturating_mul(largest_key_work))
                            .saturating_add(self.arena.len().saturating_mul(64))
                            .saturating_add(pairs.saturating_mul(1024))
                            .saturating_add(operation_count.saturating_mul(64));
                        let workspace = self
                            .arena
                            .len()
                            .saturating_mul(16)
                            .saturating_add(operation_count.saturating_mul(256))
                            .saturating_add(8192);
                        let map = if entries.is_empty() {
                            builder.ordered_atom_map(&[])?
                        } else {
                            builder.canonical_map(
                                &entries,
                                dreamvm_term::CanonicalMapBuildBudget::new(
                                    pairs,
                                    comparisons,
                                    work,
                                    workspace,
                                ),
                            )?
                        };
                        stack.truncate(start);
                        stack.push(map);
                    }
                    FastDecodeOp::CloseProplist { pairs, keep } => {
                        let pairs = keep.as_deref().map_or(pairs, |flags| {
                            (0..pairs)
                                .filter(|&index| flags.get(index).copied().unwrap_or(true))
                                .count()
                        });
                        let consumed = pairs.saturating_mul(2);
                        let start = stack
                            .len()
                            .checked_sub(consumed)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut list = builder.nil()?;
                        for entry in stack[start..].as_chunks::<2>().0.iter().rev() {
                            let pair = builder.tuple(&[entry[0], entry[1]])?;
                            list = builder.cons(pair, list)?;
                        }
                        stack.truncate(start);
                        let obj = builder.tuple(&[list])?;
                        stack.push(obj);
                    }
                }
            }
            if stack.len() != 1 {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = stack[0];
            if self.with_trailer {
                let tag = builder.atom(erly_symbols::Atom::known("has_trailer"))?;
                let trailer_bin = builder.binary(OwnedBinaryBytes::from_vec(self.trailer))?;
                let wrapped = builder.tuple(&[tag, result, trailer_bin])?;
                builder.select_result(wrapped)
            } else {
                builder.select_result(result)
            }
        });
        match plan {
            Ok(plan) => NativeYoungCursorFallback::Build(plan),
            Err(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::Capacity,
            ) => {
                NativeYoungCursorFallback::Exception(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
            }
            Err(_) => {
                NativeYoungCursorFallback::Exception(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            }
        }
    }
}

fn try_fast_decode<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_options: bool,
) -> Option<NativeOutcome<'call>> {
    use dreamvm_term::LexicalTermClass;

    let options = if has_options {
        parse_fast_decode_options(args)?
    } else {
        FastDecodeOptions::default()
    };

    let slice_bytes = (options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE);
    let byte_limit = FAST_SLICE_BYTES_MAX.min(slice_bytes);
    let supports_cursor = call.supports_young_cursor();

    let parsed = args
        .with_term_ref(0, |input| {
            if !matches!(input.class()?, LexicalTermClass::Binary { .. }) {
                return Ok(None);
            }
            let inner = input.with_binary_bytes(|bytes| {
                if bytes.len() > byte_limit {
                    return None;
                }
                let mut parser = Parser::new_arena(options.dedupe_keys);
                let mut ops = Vec::new();
                let mut arena = Vec::new();
                // Admit scratch from the bounded document size before parsing.
                // Keep the per-event reserves for unusually dense JSON.
                ops.try_reserve(bytes.len() / 8).ok()?;
                arena.try_reserve(bytes.len() / 2).ok()?;
                let mut faults: Vec<FastFaultEntry> = Vec::new();
                let track_faults = options.return_maps || options.dedupe_keys;
                if track_faults {
                    faults.try_reserve(bytes.len() / 8).ok()?;
                }
                let mut min_words = 0usize;
                let mut cold_slots = 0usize;
                let mut inline_binary_count = 0usize;
                let mut inline_binary_words = 0usize;
                let string_cost =
                    |len: u32,
                     min_words: &mut usize,
                     cold_slots: &mut usize,
                     inline_binary_count: &mut usize,
                     inline_binary_words: &mut usize| {
                        let len = len as usize;
                        if len <= 64 {
                            let words = 3 + len.div_ceil(8);
                            *min_words = min_words.saturating_add(words);
                            *inline_binary_count += 1;
                            *inline_binary_words += words;
                        } else {
                            *min_words = min_words.saturating_add(6);
                            *cold_slots = cold_slots.saturating_add(1);
                        }
                    };
                loop {
                    let event = match parser.step_arena(bytes, &mut arena) {
                        Ok(ArenaStep::Event(event)) => event,
                        Ok(ArenaStep::Finished) => {
                            let trailer_at = parser.finish(bytes, options.return_trailer).ok()?;
                            let trailer = if let Some(at) = trailer_at {
                                try_clone_bytes(&bytes[at..]).ok()?
                            } else {
                                Vec::new()
                            };
                            if faults.first().is_some_and(|f| f.fault.is_some()) {
                                return None;
                            }
                            return Some((
                                bytes.len(),
                                ops,
                                arena,
                                trailer,
                                min_words,
                                cold_slots,
                                inline_binary_count,
                                inline_binary_words,
                            ));
                        }
                        Err(_) => return None,
                    };
                    match event {
                        ArenaEvent::Scalar(ArenaScalar::OutOfRange(slice)) => {
                            if !track_faults {
                                return None;
                            }
                            if faults.try_reserve(1).is_err() || ops.try_reserve(1).is_err() {
                                return None;
                            }
                            faults.push(FastFaultEntry {
                                fault: Some(slice),
                                key: None,
                            });
                            ops.push(FastDecodeOp::Null);
                        }
                        ArenaEvent::Scalar(scalar) => {
                            ops.try_reserve(1).ok()?;
                            if track_faults {
                                faults.try_reserve(1).ok()?;
                                faults.push(FastFaultEntry {
                                    fault: None,
                                    key: None,
                                });
                            }
                            let op = match scalar {
                                ArenaScalar::Null => FastDecodeOp::Null,
                                ArenaScalar::True => FastDecodeOp::True,
                                ArenaScalar::False => FastDecodeOp::False,
                                ArenaScalar::String(s) => {
                                    string_cost(
                                        s.len,
                                        &mut min_words,
                                        &mut cold_slots,
                                        &mut inline_binary_count,
                                        &mut inline_binary_words,
                                    );
                                    FastDecodeOp::String(s)
                                }
                                ArenaScalar::Int(v) => {
                                    if !(dreamvm_term::fixnum::FIXNUM_MIN
                                        ..=dreamvm_term::fixnum::FIXNUM_MAX)
                                        .contains(&v)
                                    {
                                        min_words = min_words.saturating_add(3);
                                    }
                                    FastDecodeOp::Int(v)
                                }
                                ArenaScalar::BigInt(s) => {
                                    // BigInts occupy initialized young words, not a
                                    // cold record. Decimal digits conservatively
                                    // need at most four bits each, plus the header.
                                    let limbs = (s.len as usize).div_ceil(16);
                                    min_words = min_words.saturating_add(2 + limbs);
                                    FastDecodeOp::BigInt(s)
                                }
                                ArenaScalar::Float(v) => {
                                    min_words = min_words.saturating_add(2);
                                    FastDecodeOp::Float(v)
                                }
                                ArenaScalar::OutOfRange(_) => unreachable!(),
                            };
                            ops.push(op);
                        }
                        ArenaEvent::Key(slice) => {
                            ops.try_reserve(1).ok()?;
                            string_cost(
                                slice.len,
                                &mut min_words,
                                &mut cold_slots,
                                &mut inline_binary_count,
                                &mut inline_binary_words,
                            );
                            if track_faults {
                                faults.try_reserve(1).ok()?;
                                faults.push(FastFaultEntry {
                                    fault: None,
                                    key: Some(slice),
                                });
                            }
                            ops.push(FastDecodeOp::String(slice));
                        }
                        ArenaEvent::CloseArray { len } => {
                            ops.try_reserve(1).ok()?;
                            if track_faults {
                                let start = faults.len().checked_sub(len)?;
                                let folded =
                                    faults[start..].iter_mut().find_map(|f| f.fault.take());
                                faults.truncate(start);
                                faults.try_reserve(1).ok()?;
                                faults.push(FastFaultEntry {
                                    fault: folded,
                                    key: None,
                                });
                            }
                            min_words = min_words.saturating_add(len.saturating_mul(2));
                            ops.push(FastDecodeOp::CloseArray(len));
                        }
                        ArenaEvent::CloseObject { pairs, mut keep } => {
                            let consumed = pairs.saturating_mul(2);
                            if (track_faults && consumed > faults.len())
                                || ops.try_reserve(1).is_err()
                            {
                                return None;
                            }
                            let start = if track_faults {
                                faults.len() - consumed
                            } else {
                                0
                            };
                            if options.return_maps {
                                if pairs > 0 && !supports_cursor {
                                    // Mock backends without YoungCursor lack
                                    // binary-keyed canonical_map on NativeBuild.
                                    return None;
                                }
                                if !options.dedupe_keys && pairs > 1 && keep.is_none() {
                                    keep =
                                        dedupe_map_keys_keep_last(&faults[start..], &arena, pairs);
                                }
                                let kept_count = match keep.as_deref() {
                                    None => pairs,
                                    Some(flags) => (0..pairs)
                                        .filter(|&p| flags.get(p).copied().unwrap_or(true))
                                        .count(),
                                };
                                let folded = (0..pairs)
                                    .filter(|&pair| {
                                        keep.as_deref()
                                            .is_none_or(|k| k.get(pair).copied().unwrap_or(true))
                                            && faults[start + pair * 2 + 1].fault.is_some()
                                    })
                                    .min_by(|&left, &right| {
                                        let kl = faults[start + left * 2]
                                            .key
                                            .expect("pair has key")
                                            .as_bytes(&arena);
                                        let kr = faults[start + right * 2]
                                            .key
                                            .expect("pair has key")
                                            .as_bytes(&arena);
                                        kl.cmp(kr)
                                    })
                                    .and_then(|pair| faults[start + pair * 2 + 1].fault.take());
                                faults.truncate(start);
                                faults.push(FastFaultEntry {
                                    fault: folded,
                                    key: None,
                                });
                                let map_words = if kept_count == 0 {
                                    3
                                } else if kept_count <= 32 {
                                    kept_count.saturating_mul(2).saturating_add(4)
                                } else {
                                    kept_count.saturating_mul(6).saturating_add(16)
                                };
                                min_words = min_words.saturating_add(map_words);
                                ops.push(FastDecodeOp::CloseMap { pairs, keep });
                            } else {
                                let folded = if track_faults {
                                    (0..pairs).find_map(|pair| {
                                        let kept = keep
                                            .as_deref()
                                            .is_none_or(|k| k.get(pair).copied().unwrap_or(true));
                                        if kept {
                                            faults[start + pair * 2 + 1].fault.take()
                                        } else {
                                            None
                                        }
                                    })
                                } else {
                                    None
                                };
                                let kept_count = match keep.as_deref() {
                                    None => pairs,
                                    Some(flags) => (0..pairs)
                                        .filter(|&p| flags.get(p).copied().unwrap_or(true))
                                        .count(),
                                };
                                min_words = min_words
                                    .saturating_add(kept_count.saturating_mul(5).saturating_add(2));
                                if track_faults {
                                    faults.truncate(start);
                                    faults.try_reserve(1).ok()?;
                                    faults.push(FastFaultEntry {
                                        fault: folded,
                                        key: None,
                                    });
                                }
                                ops.push(FastDecodeOp::CloseProplist { pairs, keep });
                            }
                        }
                    }
                }
            })?;
            Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(inner.flatten())
        })
        .ok()?
        .ok()??;

    let (
        byte_len,
        ops,
        arena,
        trailer,
        mut min_direct_words,
        mut cold_slots,
        inline_binary_count,
        inline_binary_words,
    ) = parsed;
    let reductions = slice_reductions(byte_len, options.bytes_per_red);
    let extra = reductions.saturating_sub(10);

    let null_atom = options.null_atom;
    let with_trailer = options.return_trailer && !trailer.is_empty();
    if with_trailer {
        min_direct_words = min_direct_words.saturating_add(4);
        if trailer.len() <= 64 {
            min_direct_words = min_direct_words.saturating_add(3 + trailer.len().div_ceil(8));
        } else {
            min_direct_words = min_direct_words.saturating_add(6);
            cold_slots = cold_slots.saturating_add(1);
        }
    }

    if supports_cursor {
        // Parsing is complete. Pay its receipt once for either cursor or
        // prepared-plan settlement; capacity refusal does not replay parsing.
        call.charge_extra_reductions(extra);
        let mut ops_opt = Some(ops);
        let mut arena_opt = Some(arena);
        let mut trailer_opt = Some(trailer);
        let mut null_opt = Some(null_atom);
        if let Ok(Some(outcome)) = call.try_return_young_cursor(args, || {
            Box::new(JiffyDecodeYoungWriter {
                ops: ops_opt.take().expect("invoked once"),
                arena: arena_opt.take().expect("invoked once"),
                trailer: trailer_opt.take().expect("invoked once"),
                null_atom: null_opt.take().expect("invoked once"),
                with_trailer,
                extra_reductions: 0,
                min_direct_words,
                cold_slots,
                inline_binary_count,
                inline_binary_words,
            })
        }) {
            return Some(outcome);
        }
        let Some(ops) = ops_opt else {
            return Some(
                call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                    .expect("a refused cursor leaves its exception terminal vacant"),
            );
        };
        let arena = arena_opt?;
        let trailer = trailer_opt?;
        let null_atom = null_opt?;
        return try_fast_decode_return_built(
            call,
            args,
            ops,
            arena,
            trailer,
            null_atom,
            with_trailer,
            0,
        );
    }

    try_fast_decode_return_built(
        call,
        args,
        ops,
        arena,
        trailer,
        null_atom,
        with_trailer,
        extra,
    )
}

#[allow(clippy::too_many_arguments)]
fn try_fast_decode_return_built<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    ops: Vec<FastDecodeOp>,
    arena: Vec<u8>,
    trailer: Vec<u8>,
    null_atom: erly_symbols::Atom,
    with_trailer: bool,
    extra: u32,
) -> Option<NativeOutcome<'call>> {
    let outcome = call
        .return_built(args, &[], move |builder| {
            let mut stack = Vec::new();
            for op in ops {
                match op {
                    FastDecodeOp::Null => stack.push(builder.atom(null_atom.clone())?),
                    FastDecodeOp::True => {
                        stack.push(builder.atom(erly_symbols::Atom::known("true"))?)
                    }
                    FastDecodeOp::False => {
                        stack.push(builder.atom(erly_symbols::Atom::known("false"))?)
                    }
                    FastDecodeOp::String(slice) => {
                        stack.push(builder.binary(slice.as_bytes(&arena).to_vec())?)
                    }
                    FastDecodeOp::Int(value) => stack.push(builder.signed_integer(value)?),
                    FastDecodeOp::BigInt(slice) => {
                        let value = NumBigInt::parse_bytes(slice.as_bytes(&arena), 10)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        stack.push(builder.bigint(value)?)
                    }
                    FastDecodeOp::Float(value) => stack.push(builder.float(value)?),
                    FastDecodeOp::CloseArray(len) => {
                        let start = stack
                            .len()
                            .checked_sub(len)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut tail = builder.nil()?;
                        for &item in stack[start..].iter().rev() {
                            tail = builder.cons(item, tail)?;
                        }
                        stack.truncate(start);
                        stack.push(tail);
                    }
                    FastDecodeOp::CloseMap { pairs: 0, .. } => {
                        stack.push(builder.ordered_atom_map(&[])?);
                    }
                    FastDecodeOp::CloseMap { .. } => {
                        return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    FastDecodeOp::CloseProplist { pairs, keep } => {
                        let consumed = pairs.saturating_mul(2);
                        let start = stack
                            .len()
                            .checked_sub(consumed)
                            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut list = builder.nil()?;
                        for (index, entry) in
                            stack[start..].as_chunks::<2>().0.iter().enumerate().rev()
                        {
                            if keep
                                .as_deref()
                                .is_none_or(|flags| flags.get(index).copied().unwrap_or(true))
                            {
                                let pair = builder.tuple(&[entry[0], entry[1]])?;
                                list = builder.cons(pair, list)?;
                            }
                        }
                        stack.truncate(start);
                        let obj = builder.tuple(&[list])?;
                        stack.push(obj);
                    }
                }
            }
            if stack.len() != 1 {
                return Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = stack[0];
            if with_trailer {
                let tag = builder.atom(erly_symbols::Atom::known("has_trailer"))?;
                let trailer_bin = builder.binary(trailer)?;
                let wrapped = builder.tuple(&[tag, result, trailer_bin])?;
                builder.select(wrapped)
            } else {
                builder.select(result)
            }
        })
        .ok()?;
    if extra > 0 {
        call.charge_extra_reductions(extra);
    }
    Some(outcome)
}

#[derive(Clone)]
struct EncodeOptions {
    uescape: bool,
    pretty: bool,
    force_utf8: bool,
    use_nil: bool,
    escape_forward_slashes: bool,
    bytes_per_red: u32,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            uescape: false,
            pretty: false,
            force_utf8: false,
            use_nil: false,
            escape_forward_slashes: false,
            bytes_per_red: DEFAULT_BYTES_PER_RED,
        }
    }
}

struct DecodeOptions {
    return_maps: bool,
    return_trailer: bool,
    dedupe_keys: bool,
    bytes_per_red: u32,
    /// A list cell of the option list was read.
    listed: bool,
    /// The options are not a list, which no clause of `jiffy:decode/2` takes.
    not_a_list: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            return_maps: false,
            return_trailer: false,
            dedupe_keys: false,
            bytes_per_red: DEFAULT_BYTES_PER_RED,
            listed: false,
            not_a_list: false,
        }
    }
}

enum OptionTarget<'options> {
    Encode(&'options mut EncodeOptions),
    Decode(&'options mut DecodeOptions, &'options mut YieldingRootId),
}

enum OptionProgress {
    Continue,
    Done,
    Raised,
}

fn parse_options(
    context: &mut YieldingResumeContext<'_>,
    cursor: YieldingRootId,
    mut target: OptionTarget<'_>,
) -> Result<OptionProgress, YieldingResumeFailure> {
    let head = match context.pop_list_root(cursor)? {
        YieldingListCell::Cons { head } => {
            if let OptionTarget::Decode(options, _) = &mut target {
                options.listed = true;
            }
            head
        }
        YieldingListCell::Nil => {
            context.release_root(cursor)?;
            return Ok(OptionProgress::Done);
        }
        YieldingListCell::Improper => {
            // The wrapper's `decode/2` guards `is_list(Options)`, an improper
            // list passes it, and the NIF stops reading at the improper tail.
            // `encode/2` hands its options to `lists:member/2`, which rejects both.
            if let OptionTarget::Decode(options, _) = &mut target {
                options.not_a_list = !options.listed;
                context.release_root(cursor)?;
                return Ok(OptionProgress::Done);
            }
            context.raise_badarg()?;
            return Ok(OptionProgress::Raised);
        }
    };
    let parsed = if let Some(atom) = context.atom_identity(head)? {
        parse_atom_option(context, atom.as_str(), target)?
    } else if context.tuple_arity(head)? == Some(2) {
        let name = context.retain_tuple_element(head, 0)?;
        let value = context.retain_tuple_element(head, 1)?;
        let result = if let Some(name) = context.atom_identity(name)? {
            parse_tuple_option(context, name.as_str(), value, target)
        } else {
            Ok(false)
        };
        context.release_root(name)?;
        context.release_root(value)?;
        result?
    } else {
        false
    };
    context.release_root(head)?;
    if !parsed {
        context.raise_badarg()?;
        return Ok(OptionProgress::Raised);
    }
    Ok(OptionProgress::Continue)
}

fn parse_atom_option(
    context: &mut YieldingResumeContext<'_>,
    name: &str,
    target: OptionTarget<'_>,
) -> Result<bool, YieldingResumeFailure> {
    match target {
        OptionTarget::Encode(options) => match name {
            "uescape" => options.uescape = true,
            "pretty" => options.pretty = true,
            "force_utf8" => options.force_utf8 = true,
            "use_nil" => options.use_nil = true,
            "escape_forward_slashes" => options.escape_forward_slashes = true,
            _ => return Ok(false),
        },
        OptionTarget::Decode(options, null_term) => match name {
            "return_maps" => options.return_maps = true,
            // Like jiffy, `use_nil` is `{null_term, nil}`: the last of the two
            // options to appear wins.
            "use_nil" => context.replace_root(*null_term, &[], |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = builder.atom(erly_symbols::Atom::known("nil"))?;
                builder.select_result(value)
            })?,
            "return_trailer" => options.return_trailer = true,
            "dedupe_keys" => options.dedupe_keys = true,
            // TermBuilder::binary always constructs independent owned binaries
            // (avoiding pinning the entire input JSON document in memory across
            // surviving string values, and matching the flattened continuation buffer
            // needed for iodata and escaped strings), so `copy_strings` is accepted
            // as a no-op by design.
            "copy_strings" => {}
            _ => return Ok(false),
        },
    }
    Ok(true)
}

/// Parses one more option while a cursor remains. `Some(step)` ends the
/// resume early: either to yield for the next option or because an invalid
/// option raised.
fn drain_options(
    context: &mut YieldingResumeContext<'_>,
    cursor: &mut Option<YieldingRootId>,
    target: OptionTarget<'_>,
) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
    let Some(root) = *cursor else {
        return Ok(None);
    };
    match parse_options(context, root, target)? {
        OptionProgress::Continue => Ok(Some(YieldingBifStep::Yielded { reductions: 1 })),
        OptionProgress::Done => {
            *cursor = None;
            Ok(None)
        }
        OptionProgress::Raised => {
            *cursor = None;
            Ok(Some(YieldingBifStep::Complete { reductions: 1 }))
        }
    }
}

fn slice_reductions(work: usize, bytes_per_red: u32) -> u32 {
    work.div_ceil(bytes_per_red.max(1) as usize)
        .clamp(1, REDUCTIONS_PER_SLICE)
        .try_into()
        .expect("one selected jiffy slice is bounded")
}

/// jiffy's `enif_get_uint`: a non-negative integer that fits 32 bits.
fn uint32(
    context: &mut YieldingResumeContext<'_>,
    value: YieldingRootId,
) -> Result<Option<u32>, YieldingResumeFailure> {
    Ok(context
        .small_integer(value)?
        .and_then(|value| u32::try_from(value).ok()))
}

/// Bytes per reduction for `{bytes_per_red, N}` or `{bytes_per_iter, N}`.
///
/// jiffy clamps a zero to one, and counts an iteration as 4,000 reductions.
fn bytes_per_red(name: &str, count: u32) -> u32 {
    let bytes = if name == "bytes_per_iter" {
        count / REDUCTIONS_PER_SLICE as u32
    } else {
        count
    };
    bytes.max(1)
}

fn parse_tuple_option(
    context: &mut YieldingResumeContext<'_>,
    name: &str,
    value: YieldingRootId,
    target: OptionTarget<'_>,
) -> Result<bool, YieldingResumeFailure> {
    match (name, target) {
        ("bytes_per_red" | "bytes_per_iter", OptionTarget::Encode(options)) => {
            let Some(count) = uint32(context, value)? else {
                return Ok(false);
            };
            options.bytes_per_red = bytes_per_red(name, count);
            Ok(true)
        }
        ("bytes_per_red" | "bytes_per_iter", OptionTarget::Decode(options, _)) => {
            let Some(count) = uint32(context, value)? else {
                return Ok(false);
            };
            options.bytes_per_red = bytes_per_red(name, count);
            Ok(true)
        }
        ("null_term", OptionTarget::Decode(_, null_term)) => {
            if context.atom_identity(value)?.is_none() {
                return Ok(false);
            }
            let replacement = context.retain_root(value)?;
            context.release_root(*null_term)?;
            *null_term = replacement;
            Ok(true)
        }
        _ => Ok(false),
    }
}

enum EncodeTask {
    Value {
        root: YieldingRootId,
        indent: usize,
    },
    ArrayTail {
        root: YieldingRootId,
        indent: usize,
    },
    ObjectTail {
        root: YieldingRootId,
        indent: usize,
        first: bool,
    },
    MapDrain {
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        indent: usize,
    },
    Iodata(IodataPiece),
    CloseArray {
        indent: usize,
    },
    CloseObject {
        indent: usize,
    },
}

#[derive(Clone, Copy)]
enum IodataPosition {
    Element,
    Tail,
}

struct IodataPiece {
    root: YieldingRootId,
    position: IodataPosition,
    offset: usize,
}

struct EncodeContinuation {
    options_cursor: Option<YieldingRootId>,
    options: EncodeOptions,
    nil_factory: YieldingRootId,
    unused_null: Option<YieldingRootId>,
    tasks: Vec<EncodeTask>,
    out: Vec<u8>,
}

impl EncodeContinuation {
    fn new(
        input: YieldingRootId,
        options_cursor: Option<YieldingRootId>,
        nil_factory: YieldingRootId,
        null_term: YieldingRootId,
    ) -> Self {
        Self {
            options_cursor,
            options: EncodeOptions::default(),
            nil_factory,
            unused_null: Some(null_term),
            tasks: vec![EncodeTask::Value {
                root: input,
                indent: 0,
            }],
            out: Vec::new(),
        }
    }

    fn reductions(&self, work: usize) -> u32 {
        slice_reductions(work, self.options.bytes_per_red)
    }

    fn write_indent(&mut self, indent: usize) {
        self.out
            .resize(self.out.len().saturating_add(indent * 2), b' ');
    }

    fn write_close(&mut self, indent: usize, close: u8) {
        if self.options.pretty {
            self.out.push(b'\n');
            self.write_indent(indent);
        }
        self.out.push(close);
    }

    fn write_string(&mut self, bytes: &[u8]) -> Result<(), ()> {
        write_json_string(&mut self.out, &self.options, bytes)
    }

    fn raise_invalid(
        context: &mut YieldingResumeContext<'_>,
        kind: &'static str,
        offender: YieldingRootId,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_error(&[offender], move |builder, roots| {
            let detail = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tag = builder.atom(erly_symbols::Atom::known(kind))?;
            let reason = builder.tuple(&[tag, detail])?;
            builder.select_result(reason)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }

    fn write_key(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<bool, YieldingResumeFailure> {
        if let Some(number) = context.number(root)? {
            self.out.push(b'"');
            match number {
                RegionSetNumber::Small(value) => write_small_integer(&mut self.out, value),
                RegionSetNumber::BigInt(value) => write!(self.out, "{value}"),
                RegionSetNumber::Float(value) => write_float(&mut self.out, value),
            }
            .expect("writing to Vec cannot fail");
            self.out.push(b'"');
            context.release_root(root)?;
            return Ok(true);
        }
        if let Some(atom) = context.atom_identity(root)? {
            self.write_string(atom.as_str().as_bytes())
                .map_err(|_| YieldingResumeFailure::Projection)?;
            context.release_root(root)?;
            return Ok(true);
        }
        if let Some(len) = context.binary_len(root)? {
            let ok = context.with_binary_window(root, 0, len, |bytes| self.write_string(bytes))?;
            match ok {
                Some(Ok(())) => {
                    context.release_root(root)?;
                    return Ok(true);
                }
                Some(Err(())) => return Ok(false),
                None => return Err(YieldingResumeFailure::Projection),
            }
        }
        Ok(false)
    }

    fn member_prefix(&mut self, indent: usize, comma: bool) {
        if comma {
            self.out.push(b',');
        }
        if self.options.pretty {
            self.out.push(b'\n');
            self.write_indent(indent + 1);
        }
    }

    fn run_task(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        task: EncodeTask,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        match task {
            EncodeTask::Value { root, indent } => {
                if let Some(number) = context.number(root)? {
                    match number {
                        RegionSetNumber::Small(value) => write_small_integer(&mut self.out, value),
                        RegionSetNumber::BigInt(value) => write!(self.out, "{value}"),
                        RegionSetNumber::Float(value) if value.is_finite() => {
                            write_float(&mut self.out, value)
                        }
                        RegionSetNumber::Float(_) => {
                            return Self::raise_invalid(context, "invalid_ejson", root).map(Some);
                        }
                    }
                    .expect("writing to Vec cannot fail");
                    context.release_root(root)?;
                    return Ok(None);
                }
                if let Some(atom) = context.atom_identity(root)? {
                    match atom.as_str() {
                        "true" | "false" | "null" => {
                            self.out.extend_from_slice(atom.as_str().as_bytes())
                        }
                        "nil" if self.options.use_nil => self.out.extend_from_slice(b"null"),
                        other => self
                            .write_string(other.as_bytes())
                            .map_err(|_| YieldingResumeFailure::Projection)?,
                    }
                    context.release_root(root)?;
                    return Ok(None);
                }
                if let Some(len) = context.binary_len(root)? {
                    let result = context
                        .with_binary_window(root, 0, len, |bytes| self.write_string(bytes))?;
                    match result {
                        Some(Ok(())) => {
                            context.release_root(root)?;
                            return Ok(None);
                        }
                        Some(Err(())) => {
                            return Self::raise_invalid(context, "invalid_string", root).map(Some);
                        }
                        None => return Err(YieldingResumeFailure::Projection),
                    }
                }
                match context.pop_list_root(root)? {
                    YieldingListCell::Nil => {
                        self.out.extend_from_slice(b"[]");
                        context.release_root(root)?;
                        return Ok(None);
                    }
                    YieldingListCell::Cons { head } => {
                        self.out.push(b'[');
                        if self.options.pretty {
                            self.out.push(b'\n');
                            self.write_indent(indent + 1);
                        }
                        self.tasks.push(EncodeTask::CloseArray { indent });
                        self.tasks.push(EncodeTask::ArrayTail { root, indent });
                        self.tasks.push(EncodeTask::Value {
                            root: head,
                            indent: indent + 1,
                        });
                        return Ok(None);
                    }
                    YieldingListCell::Improper => {}
                }
                if let Some(arity) = context.tuple_arity(root)? {
                    if arity == 1 {
                        let list = context.retain_tuple_element(root, 0)?;
                        context.release_root(root)?;
                        self.out.push(b'{');
                        self.tasks.push(EncodeTask::CloseObject { indent });
                        self.tasks.push(EncodeTask::ObjectTail {
                            root: list,
                            indent,
                            first: true,
                        });
                        return Ok(None);
                    }
                    if arity == 2 {
                        let tag = context.retain_tuple_element(root, 0)?;
                        let payload = context.retain_tuple_element(root, 1)?;
                        if context
                            .atom_identity(tag)?
                            .as_ref()
                            .map(|atom| atom.as_str())
                            == Some("json")
                        {
                            context.release_root(tag)?;
                            context.release_root(root)?;
                            self.tasks.push(EncodeTask::Iodata(IodataPiece {
                                root: payload,
                                position: IodataPosition::Tail,
                                offset: 0,
                            }));
                            return Ok(None);
                        }
                        context.release_root(tag)?;
                        context.release_root(payload)?;
                    }
                    return Self::raise_invalid(context, "invalid_ejson", root).map(Some);
                }
                if let Some(snapshot) = context.open_map_snapshot(
                    root,
                    YieldingMapSnapshotDirection::Reverse,
                    YieldingMapSnapshotRole::Association,
                    dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
                )? {
                    let accumulator = context.retain_root(self.nil_factory)?;
                    self.out.push(b'{');
                    self.tasks.push(EncodeTask::CloseObject { indent });
                    self.tasks.push(EncodeTask::MapDrain {
                        snapshot,
                        accumulator,
                        indent,
                    });
                    return Ok(None);
                }
                Self::raise_invalid(context, "invalid_ejson", root).map(Some)
            }
            EncodeTask::ArrayTail { root, indent } => match context.pop_list_root(root)? {
                YieldingListCell::Nil => {
                    context.release_root(root)?;
                    Ok(None)
                }
                YieldingListCell::Improper => {
                    context.release_root(root)?;
                    Ok(None)
                }
                YieldingListCell::Cons { head } => {
                    self.out.push(b',');
                    if self.options.pretty {
                        self.out.push(b'\n');
                        self.write_indent(indent + 1);
                    }
                    self.tasks.push(EncodeTask::ArrayTail { root, indent });
                    self.tasks.push(EncodeTask::Value {
                        root: head,
                        indent: indent + 1,
                    });
                    Ok(None)
                }
            },
            EncodeTask::ObjectTail {
                root,
                indent,
                first,
            } => match context.pop_list_root(root)? {
                YieldingListCell::Nil => {
                    context.release_root(root)?;
                    Ok(None)
                }
                YieldingListCell::Improper => {
                    Self::raise_invalid(context, "invalid_ejson", root).map(Some)
                }
                YieldingListCell::Cons { head } => {
                    if context.tuple_arity(head)? != Some(2) {
                        return Self::raise_invalid(context, "invalid_object_member", head)
                            .map(Some);
                    }
                    let key = context.retain_tuple_element(head, 0)?;
                    let value = context.retain_tuple_element(head, 1)?;
                    context.release_root(head)?;
                    self.member_prefix(indent, !first);
                    if !self.write_key(context, key)? {
                        return Self::raise_invalid(context, "invalid_object_member_key", key)
                            .map(Some);
                    }
                    if self.options.pretty {
                        self.out.extend_from_slice(b" : ");
                    } else {
                        self.out.push(b':');
                    }
                    self.tasks.push(EncodeTask::ObjectTail {
                        root,
                        indent,
                        first: false,
                    });
                    self.tasks.push(EncodeTask::Value {
                        root: value,
                        indent: indent + 1,
                    });
                    Ok(None)
                }
            },
            EncodeTask::MapDrain {
                snapshot,
                accumulator,
                indent,
            } => match context.advance_map_snapshot(snapshot, accumulator)? {
                YieldingMapSnapshotStep::Pending { reductions } => {
                    self.tasks.push(EncodeTask::MapDrain {
                        snapshot,
                        accumulator,
                        indent,
                    });
                    Ok(Some(YieldingBifStep::Yielded {
                        reductions: u32::try_from(reductions.max(1)).unwrap_or(u32::MAX),
                    }))
                }
                YieldingMapSnapshotStep::End => {
                    self.tasks.push(EncodeTask::ObjectTail {
                        root: accumulator,
                        indent,
                        first: true,
                    });
                    Ok(None)
                }
                YieldingMapSnapshotStep::Advanced { has_more } => {
                    if has_more {
                        self.tasks.push(EncodeTask::MapDrain {
                            snapshot,
                            accumulator,
                            indent,
                        });
                    } else {
                        self.tasks.push(EncodeTask::ObjectTail {
                            root: accumulator,
                            indent,
                            first: true,
                        });
                    }
                    Ok(None)
                }
            },
            EncodeTask::Iodata(mut piece) => {
                if let Some(len) = context.binary_len(piece.root)? {
                    let remaining = len.saturating_sub(piece.offset);
                    let take = remaining.min(16 * 1024);
                    let copied =
                        context.with_binary_window(piece.root, piece.offset, take, |bytes| {
                            self.out.extend_from_slice(bytes);
                        })?;
                    if copied.is_none() {
                        return Err(YieldingResumeFailure::Projection);
                    }
                    piece.offset += take;
                    if piece.offset < len {
                        self.tasks.push(EncodeTask::Iodata(piece));
                    } else {
                        context.release_root(piece.root)?;
                    }
                    return Ok(None);
                }
                match context.pop_list_root(piece.root)? {
                    YieldingListCell::Nil => {
                        context.release_root(piece.root)?;
                        Ok(None)
                    }
                    YieldingListCell::Cons { head } => {
                        self.tasks.push(EncodeTask::Iodata(IodataPiece {
                            root: piece.root,
                            position: IodataPosition::Tail,
                            offset: 0,
                        }));
                        self.tasks.push(EncodeTask::Iodata(IodataPiece {
                            root: head,
                            position: IodataPosition::Element,
                            offset: 0,
                        }));
                        Ok(None)
                    }
                    YieldingListCell::Improper => {
                        if matches!(piece.position, IodataPosition::Element)
                            && let Some(value) = context.small_integer(piece.root)?
                            && let Ok(value) = u8::try_from(value)
                        {
                            self.out.push(value);
                            context.release_root(piece.root)?;
                            return Ok(None);
                        }
                        Self::raise_invalid(context, "invalid_ejson", piece.root).map(Some)
                    }
                }
            }
            EncodeTask::CloseArray { indent } => {
                self.write_close(indent, b']');
                Ok(None)
            }
            EncodeTask::CloseObject { indent } => {
                self.write_close(indent, b'}');
                Ok(None)
            }
        }
    }
}

impl YieldingBifContinuation for EncodeContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(null) = self.unused_null.take() {
            context.release_root(null)?;
        }
        if let Some(step) = drain_options(
            context,
            &mut self.options_cursor,
            OptionTarget::Encode(&mut self.options),
        )? {
            return Ok(step);
        }
        let start = self.out.len();
        let limit = (self.options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE);
        while let Some(task) = self.tasks.pop() {
            if let Some(terminal) = self.run_task(context, task)? {
                return Ok(terminal);
            }
            if self.out.len().saturating_sub(start) >= limit && !self.tasks.is_empty() {
                return Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions(self.out.len() - start),
                });
            }
        }
        context.release_root(self.nil_factory)?;
        let work = self.out.len().saturating_sub(start);
        let bytes = try_clone_bytes(&self.out)?;
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(result)
        })?;
        self.out.clear();
        Ok(YieldingBifStep::Complete {
            reductions: self.reductions(work),
        })
    }
}

struct DecodeContinuation {
    options_cursor: Option<YieldingRootId>,
    options: DecodeOptions,
    nil_factory: YieldingRootId,
    null_term: YieldingRootId,
    true_term: Option<YieldingRootId>,
    false_term: Option<YieldingRootId>,
    input: Option<YieldingRootId>,
    flatten: Vec<IodataPiece>,
    bytes: Vec<u8>,
    /// Whether the next flattened piece is the call's data argument itself.
    at_data: bool,
    parser: Option<Parser>,
    /// Per result, the number jiffy's `finish_decode` reaches first in that
    /// value when it is not a finite double. Parallel to `results`.
    faults: Vec<Option<Vec<u8>>>,
    trailer: Vec<u8>,
    results: Vec<YieldingRootId>,
    parsed: bool,
    initialized_null: bool,
}

impl DecodeContinuation {
    fn new(
        input: YieldingRootId,
        options_cursor: Option<YieldingRootId>,
        nil_factory: YieldingRootId,
        null_term: YieldingRootId,
    ) -> Self {
        Self {
            options_cursor,
            options: DecodeOptions::default(),
            nil_factory,
            null_term,
            true_term: None,
            false_term: None,
            input: Some(input),
            flatten: Vec::new(),
            bytes: Vec::new(),
            at_data: true,
            parser: None,
            faults: Vec::new(),
            trailer: Vec::new(),
            results: Vec::new(),
            parsed: false,
            initialized_null: false,
        }
    }

    fn reductions(&self, work: usize) -> u32 {
        slice_reductions(work, self.options.bytes_per_red)
    }

    fn raise_fault(
        context: &mut YieldingResumeContext<'_>,
        position: usize,
        kind: &'static str,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let position = i64::try_from(position).unwrap_or(i64::MAX);
        context.raise_error(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let position = builder.signed_integer(position)?;
            let kind = builder.atom(erly_symbols::Atom::known(kind))?;
            let reason = builder.tuple(&[position, kind])?;
            builder.select_result(reason)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }

    fn flatten_slice(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        limit: usize,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        if let Some(input) = self.input.take() {
            self.flatten.push(IodataPiece {
                root: input,
                position: IodataPosition::Tail,
                offset: 0,
            });
        }
        let start = self.bytes.len();
        while self.bytes.len().saturating_sub(start) < limit {
            let Some(mut piece) = self.flatten.pop() else {
                return Ok(None);
            };
            let is_data = std::mem::take(&mut self.at_data);
            if let Some(len) = context.binary_len(piece.root)? {
                let allowance = limit.saturating_sub(self.bytes.len() - start);
                let take = len.saturating_sub(piece.offset).min(allowance.max(1));
                let old = self.bytes.len();
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                self.bytes.resize(old + take, 0);
                if !context.copy_binary_window(piece.root, piece.offset, &mut self.bytes[old..])? {
                    return Err(YieldingResumeFailure::Projection);
                }
                piece.offset += take;
                if piece.offset < len {
                    self.flatten.push(piece);
                } else {
                    context.release_root(piece.root)?;
                }
                continue;
            }
            match context.pop_list_root(piece.root)? {
                YieldingListCell::Nil => context.release_root(piece.root)?,
                YieldingListCell::Cons { head } => {
                    self.flatten.push(IodataPiece {
                        root: piece.root,
                        position: IodataPosition::Tail,
                        offset: 0,
                    });
                    self.flatten.push(IodataPiece {
                        root: head,
                        position: IodataPosition::Element,
                        offset: 0,
                    });
                }
                YieldingListCell::Improper => {
                    if matches!(piece.position, IodataPosition::Element)
                        && let Some(value) = context.small_integer(piece.root)?
                        && let Ok(value) = u8::try_from(value)
                    {
                        self.bytes.push(value);
                        context.release_root(piece.root)?;
                        continue;
                    }
                    // The wrapper has no clause for data that is neither a
                    // binary nor a list; bad content inside a list fails
                    // `iolist_to_binary/1` first.
                    return if is_data {
                        Self::raise_atom(context, "function_clause").map(Some)
                    } else {
                        context.raise_badarg()?;
                        Ok(Some(YieldingBifStep::Complete { reductions: 1 }))
                    };
                }
            }
        }
        Ok(Some(YieldingBifStep::Yielded {
            reductions: self.reductions(self.bytes.len() - start),
        }))
    }

    fn raise_atom(
        context: &mut YieldingResumeContext<'_>,
        reason: &'static str,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_error(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known(reason))?;
            builder.select_result(reason)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }

    /// Release every value built so far, then raise jiffy's `{Position, Kind}`.
    fn fail(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        position: usize,
        kind: &'static str,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.release_results(context)?;
        Self::raise_fault(context, position, kind)
    }

    fn release_results(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        self.faults.clear();
        while let Some(root) = self.results.pop() {
            context.release_root(root)?;
        }
        Ok(())
    }

    fn push_result(
        &mut self,
        root: YieldingRootId,
        fault: Option<Vec<u8>>,
    ) -> Result<(), YieldingResumeFailure> {
        self.results
            .try_reserve(1)
            .and_then(|()| self.faults.try_reserve(1))
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        self.results.push(root);
        self.faults.push(fault);
        Ok(())
    }

    fn new_target(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        context.retain_root(self.nil_factory)
    }

    /// Build one value into a fresh root and push it on the result stack.
    fn build_value(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        let target = self.new_target(context)?;
        let installed = context
            .replace_root(target, &[], build)
            .and_then(|()| self.push_result(target, None));
        if let Err(error) = installed {
            context.release_root(target)?;
            return Err(error);
        }
        Ok(())
    }

    fn build_binary(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        bytes: Vec<u8>,
    ) -> Result<(), YieldingResumeFailure> {
        self.build_value(context, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(value)
        })
    }

    fn build_scalar(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        scalar: Scalar,
    ) -> Result<(), YieldingResumeFailure> {
        match scalar {
            Scalar::Null => {
                let root = context.retain_root(self.null_term)?;
                self.push_result(root, None).inspect_err(|_| {
                    let _ = context.release_root(root);
                })
            }
            Scalar::True | Scalar::False => {
                let is_true = scalar == Scalar::True;
                let existing = if is_true {
                    self.true_term
                } else {
                    self.false_term
                };
                let cached_root = match existing {
                    Some(root) => root,
                    None => {
                        let target = self.new_target(context)?;
                        let name = if is_true { "true" } else { "false" };
                        if let Err(error) =
                            context.replace_root(target, &[], move |builder, roots| {
                                debug_assert!(roots.is_empty());
                                let value = builder.atom(erly_symbols::Atom::known(name))?;
                                builder.select_result(value)
                            })
                        {
                            context.release_root(target)?;
                            return Err(error);
                        }
                        if is_true {
                            self.true_term = Some(target);
                        } else {
                            self.false_term = Some(target);
                        }
                        target
                    }
                };
                let root = context.retain_root(cached_root)?;
                self.push_result(root, None).inspect_err(|_| {
                    let _ = context.release_root(root);
                })
            }
            Scalar::String(bytes) => self.build_binary(context, bytes),
            Scalar::Int(value) => self.build_value(context, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = builder.signed_integer(value)?;
                builder.select_result(value)
            }),
            Scalar::BigInt(text) => {
                let value =
                    NumBigInt::parse_bytes(&text, 10).ok_or(YieldingResumeFailure::Projection)?;
                self.build_value(context, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.bigint(value)?;
                    builder.select_result(value)
                })
            }
            Scalar::Float(value) => self.build_value(context, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = builder.float(value)?;
                builder.select_result(value)
            }),
            Scalar::OutOfRange(text) => {
                // A placeholder keeps the stack shape. The call raises
                // `{range, Text}` only if the finished value still holds it.
                let root = self.new_target(context)?;
                self.push_result(root, Some(text)).inspect_err(|_| {
                    let _ = context.release_root(root);
                })
            }
        }
    }

    /// Replace the `consumed` topmost results with the container `target`
    /// and release the roots the container no longer needs.
    fn finish_container(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
        consumed: usize,
        release: impl IntoIterator<Item = YieldingRootId>,
        fault: Option<Vec<u8>>,
    ) -> Result<(), YieldingResumeFailure> {
        self.results.truncate(self.results.len() - consumed);
        self.faults.truncate(self.results.len());
        for root in release {
            context.release_root(root)?;
        }
        self.push_result(target, fault)
    }

    fn close_array(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        len: usize,
    ) -> Result<(), YieldingResumeFailure> {
        if len > self.results.len() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let start = self.results.len() - len;
        let target = self.new_target(context)?;
        let result = context.replace_root(target, &self.results[start..], |builder, local| {
            let mut tail = builder.nil()?;
            for index in (0..local.len()).rev() {
                let value = builder.existing(
                    local
                        .get(index)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                tail = builder.cons(value, tail)?;
            }
            builder.select_result(tail)
        });
        if let Err(error) = result {
            context.release_root(target)?;
            return Err(error);
        }
        let fault = self.faults[start..].iter_mut().find_map(Option::take);
        self.faults.truncate(start);
        for root in self.results.drain(start..) {
            context.release_root(root)?;
        }
        self.push_result(target, fault)
    }

    /// The out-of-range number jiffy's `finish_decode` reaches first in an
    /// object, looking only at members that survive in the finished value.
    ///
    /// `start` indexes the first of the members' roots, key then value, in
    /// document order; the values' faults sit on top of `self.faults`.
    fn object_fault(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        start: usize,
        keep: Option<&[bool]>,
    ) -> Result<Option<Vec<u8>>, YieldingResumeFailure> {
        let all = &self.results[start..];
        let base = self.faults.len() - all.len();
        let kept = |pair: usize| keep.is_none_or(|keep| keep.get(pair).copied().unwrap_or(true));
        let faulted =
            |faults: &[Option<Vec<u8>>], pair: usize| faults[base + pair * 2 + 1].is_some();
        let pairs = all.len() / 2;
        if !(0..pairs).any(|pair| kept(pair) && faulted(&self.faults, pair)) {
            return Ok(None);
        }
        let mut survivors: Vec<usize> = (0..pairs).filter(|pair| kept(*pair)).collect();
        if !self.options.return_maps {
            let first = survivors
                .into_iter()
                .find(|pair| faulted(&self.faults, *pair));
            return Ok(first.and_then(|pair| self.faults[base + pair * 2 + 1].take()));
        }
        let mut keys = Vec::new();
        keys.try_reserve_exact(pairs)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        for pair in 0..pairs {
            keys.push(binary_bytes(context, all[pair * 2])?);
        }
        // A map keeps the last value of a repeated key.
        let mut last = std::collections::HashMap::new();
        for pair in &survivors {
            last.insert(keys[*pair].as_slice(), *pair);
        }
        survivors.retain(|pair| last.get(keys[*pair].as_slice()) == Some(pair));
        // `maps:map` visits a map's values in key order.
        let first = survivors
            .into_iter()
            .filter(|pair| faulted(&self.faults, *pair))
            .min_by(|left, right| keys[*left].cmp(&keys[*right]));
        Ok(first.and_then(|pair| self.faults[base + pair * 2 + 1].take()))
    }

    fn close_object(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        pairs: usize,
        keep: Option<&[bool]>,
    ) -> Result<(), YieldingResumeFailure> {
        fn build_ejson_object<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            local: dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
            let count = local.len() / 2;
            let mut tail = builder.nil()?;
            for pair in (0..count).rev() {
                let key = builder.existing(
                    local
                        .get(pair * 2)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let value = builder.existing(
                    local
                        .get(pair * 2 + 1)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let member = builder.tuple(&[key, value])?;
                tail = builder.cons(member, tail)?;
            }
            let object = builder.tuple(&[tail])?;
            builder.select_result(object)
        }

        let consumed = pairs.saturating_mul(2);
        if consumed > self.results.len() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let start = self.results.len() - consumed;
        let fault = self.object_fault(context, start, keep)?;
        if self.options.return_maps {
            let (members, dropped) = match keep {
                Some(keep) => {
                    let mut members = Vec::new();
                    let mut dropped = Vec::new();
                    members
                        .try_reserve_exact(pairs)
                        .and_then(|()| dropped.try_reserve_exact(consumed))
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    for (index, pair) in self.results[start..].as_chunks::<2>().0.iter().enumerate()
                    {
                        if keep.get(index).copied().unwrap_or(true) {
                            members.push((pair[0], pair[1]));
                        } else {
                            dropped.extend_from_slice(pair);
                        }
                    }
                    (members, Some(dropped))
                }
                None => {
                    let mut members = Vec::new();
                    members
                        .try_reserve_exact(pairs)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    members.extend(
                        self.results[start..]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| (pair[0], pair[1])),
                    );
                    (members, None)
                }
            };
            let target = self.new_target(context)?;
            if let Err(error) = context.replace_root_with_canonical_map(target, &members) {
                context.release_root(target)?;
                return Err(error);
            }
            if let Some(dropped) = dropped {
                return self.finish_container(context, target, consumed, dropped, fault);
            }
            self.results.truncate(start);
            self.faults.truncate(start);
            return self.push_result(target, fault);
        }

        let kept = match keep {
            Some(keep) => {
                let mut kept = Vec::new();
                kept.try_reserve_exact(consumed)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                for (index, pair) in self.results[start..].as_chunks::<2>().0.iter().enumerate() {
                    if keep.get(index).copied().unwrap_or(true) {
                        kept.extend_from_slice(pair);
                    }
                }
                Some(kept)
            }
            None => None,
        };
        let target = self.new_target(context)?;
        let roots = kept.as_deref().unwrap_or(&self.results[start..]);
        if let Err(error) = context.replace_root(target, roots, build_ejson_object) {
            context.release_root(target)?;
            return Err(error);
        }
        self.faults.truncate(start);
        for root in self.results.drain(start..) {
            context.release_root(root)?;
        }
        self.push_result(target, fault)
    }

    fn apply(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        event: Event,
    ) -> Result<(), YieldingResumeFailure> {
        match event {
            Event::Scalar(scalar) => self.build_scalar(context, scalar),
            Event::Key(name) => self.build_binary(context, name),
            Event::CloseArray { len } => self.close_array(context, len),
            Event::CloseObject { pairs, keep } => {
                self.close_object(context, pairs, keep.as_deref())
            }
        }
    }

    /// Consume parser events until the slice budget is spent or the document
    /// ends. Returns `None` once the document is complete.
    fn drive_parser(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        parser: &mut Parser,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let start = parser.position();
        let yield_at = start.saturating_add(
            (self.options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE),
        );
        let mut events = 0;
        loop {
            let event = match parser.step(&self.bytes, yield_at) {
                Ok(Step::Event(event)) => event,
                Ok(Step::Yield) => break,
                Ok(Step::Finished) => {
                    return match parser.finish(&self.bytes, self.options.return_trailer) {
                        Ok(trailer) => {
                            if let Some(at) = trailer {
                                self.trailer = try_clone_bytes(&self.bytes[at..])?;
                            }
                            self.parsed = true;
                            self.bytes = Vec::new();
                            Ok(None)
                        }
                        Err(failure) => self.syntax_failure(context, failure).map(Some),
                    };
                }
                Err(failure) => return self.syntax_failure(context, failure).map(Some),
            };
            self.apply(context, event)?;
            events += 1;
            if events >= REDUCTIONS_PER_SLICE {
                break;
            }
        }
        let work = self.reductions(parser.position() - start);
        Ok(Some(YieldingBifStep::Yielded {
            reductions: work.max(u32::try_from(events).unwrap_or(u32::MAX)).max(1),
        }))
    }

    fn syntax_failure(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        failure: Failure,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match failure {
            Failure::Syntax { position, kind } => self.fail(context, position, kind),
            Failure::Allocation => Err(YieldingResumeFailure::Allocation),
        }
    }

    fn complete(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(Some(text)) = self.faults.first() {
            let text = try_clone_bytes(text)?;
            self.release_results(context)?;
            context.raise_error(&[], move |builder, roots| {
                debug_assert!(roots.is_empty());
                let tag = builder.atom(erly_symbols::Atom::known("range"))?;
                let text = builder.binary(OwnedBinaryBytes::from_vec(text))?;
                let reason = builder.tuple(&[tag, text])?;
                builder.select_result(reason)
            })?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let [result] = self.results.as_slice() else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        let result = *result;
        if self.options.return_trailer && !self.trailer.is_empty() {
            let trailer = try_clone_bytes(&self.trailer)?;
            context.return_term(&[result], move |builder, roots| {
                let tag = builder.atom(erly_symbols::Atom::known("has_trailer"))?;
                let result = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let trailer = builder.binary(OwnedBinaryBytes::from_vec(trailer))?;
                let tuple = builder.tuple(&[tag, result, trailer])?;
                builder.select_result(tuple)
            })?;
            self.trailer.clear();
        } else {
            context.return_root(result)?;
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

impl YieldingBifContinuation for DecodeContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.initialized_null {
            context.replace_root(self.null_term, &[], |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = builder.atom(erly_symbols::Atom::known("null"))?;
                builder.select_result(value)
            })?;
            self.initialized_null = true;
        }
        if let Some(step) = drain_options(
            context,
            &mut self.options_cursor,
            OptionTarget::Decode(&mut self.options, &mut self.null_term),
        )? {
            return Ok(step);
        }
        if !self.flatten.is_empty() || self.input.is_some() {
            let limit = (self.options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE);
            if let Some(step) = self.flatten_slice(context, limit)? {
                return Ok(step);
            }
        }
        if self.options.not_a_list {
            return Self::raise_atom(context, "function_clause");
        }
        if !self.parsed {
            let mut parser = self
                .parser
                .take()
                .unwrap_or_else(|| Parser::new(self.options.dedupe_keys));
            let driven = self.drive_parser(context, &mut parser);
            self.parser = Some(parser);
            if let Some(step) = driven? {
                return Ok(step);
            }
        }
        self.complete(context)
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;
    use std::collections::{BTreeSet, HashMap};

    use dreamvm_error::{
        YieldingBuildTarget, YieldingEquality, YieldingResumeDestination, YieldingResumeTerminal,
    };

    use super::*;

    #[test]
    fn selected_jiffy_entries_are_registered_exactly_once() {
        let registered = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
            .filter(|entry| entry.native_impl == "dreamvm-bif-jiffy")
            .map(|entry| (entry.module, entry.function, entry.arity))
            .collect::<BTreeSet<_>>();
        let expected = [
            ("jiffy", "decode", 1),
            ("jiffy", "decode", 2),
            ("jiffy", "encode", 1),
            ("jiffy", "encode", 2),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        assert_eq!(registered, expected);
    }

    #[derive(Clone)]
    enum MockValue {
        Nil,
        Binary(Vec<u8>),
        Number(i64),
        Atom(erly_symbols::Atom),
        Map,
        Built,
    }

    struct MockDestination {
        values: HashMap<YieldingRootId, MockValue>,
        next_slot: usize,
        returned: bool,
        badarg: bool,
        install_attempts: usize,
        opened_snapshot: Option<(
            YieldingMapSnapshotId,
            YieldingMapSnapshotDirection,
            YieldingMapSnapshotRole,
        )>,
        snapshot_steps: usize,
    }

    impl MockDestination {
        fn new(values: impl IntoIterator<Item = MockValue>) -> Self {
            let mut destination = Self {
                values: HashMap::new(),
                next_slot: 0,
                returned: false,
                badarg: false,
                install_attempts: 0,
                opened_snapshot: None,
                snapshot_steps: 0,
            };
            for value in values {
                let root = destination.mint(value);
                assert_eq!(root.resident_parts().1 + 1, destination.next_slot);
            }
            destination
        }

        fn root(index: usize) -> YieldingRootId {
            YieldingRootId::from_resident_parts(
                NonZeroU64::new(1).unwrap(),
                index,
                NonZeroU64::new(1).unwrap(),
            )
        }

        fn mint(&mut self, value: MockValue) -> YieldingRootId {
            let root = Self::root(self.next_slot);
            self.next_slot += 1;
            self.values.insert(root, value);
            root
        }

        fn value(&self, root: YieldingRootId) -> Result<&MockValue, YieldingResumeFailure> {
            self.values
                .get(&root)
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }
    }

    impl YieldingResumeDestination for MockDestination {
        fn pop_list_root(
            &mut self,
            source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            Ok(match self.value(source)? {
                MockValue::Nil => YieldingListCell::Nil,
                _ => YieldingListCell::Improper,
            })
        }

        fn tuple_arity(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            self.value(root)?;
            Ok(None)
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            Err(YieldingResumeFailure::Projection)
        }

        fn retain_root(
            &mut self,
            source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            let value = self.value(source)?.clone();
            Ok(self.mint(value))
        }

        fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            self.values
                .remove(&root)
                .map(|_| ())
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn roots_equal(
            &mut self,
            left: YieldingRootId,
            right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            self.value(left)?;
            self.value(right)?;
            Ok(left == right)
        }

        fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            self.value(root)?;
            Ok(root.resident_parts().1 as u64)
        }

        fn binary_len(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Ok(match self.value(root)? {
                MockValue::Binary(bytes) => Some(bytes.len()),
                _ => None,
            })
        }

        fn copy_binary_window(
            &mut self,
            root: YieldingRootId,
            start: usize,
            destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            let MockValue::Binary(bytes) = self.value(root)? else {
                return Ok(false);
            };
            let Some(end) = start.checked_add(destination.len()) else {
                return Ok(false);
            };
            let Some(bytes) = bytes.get(start..end) else {
                return Ok(false);
            };
            destination.copy_from_slice(bytes);
            Ok(true)
        }

        fn small_integer(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            Ok(match self.value(root)? {
                MockValue::Number(value) => Some(*value),
                _ => None,
            })
        }

        fn number(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<RegionSetNumber>, YieldingResumeFailure> {
            Ok(match self.value(root)? {
                MockValue::Number(value) => Some(RegionSetNumber::Small(*value)),
                _ => None,
            })
        }

        fn atom_identity(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
            Ok(match self.value(root)? {
                MockValue::Atom(atom) => Some(atom.clone()),
                _ => None,
            })
        }

        fn install_map_snapshot_step(
            &mut self,
            snapshot: YieldingMapSnapshotId,
            accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            self.value(accumulator)?;
            if !self
                .opened_snapshot
                .is_some_and(|(opened, _, _)| opened == snapshot)
            {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            self.snapshot_steps += 1;
            Ok(if self.snapshot_steps == 1 {
                YieldingMapSnapshotStep::Pending { reductions: 7 }
            } else if self.snapshot_steps == 2 {
                YieldingMapSnapshotStep::End
            } else {
                return Err(YieldingResumeFailure::InvalidRoot);
            })
        }

        fn open_map_snapshot(
            &mut self,
            map: YieldingRootId,
            direction: YieldingMapSnapshotDirection,
            role: YieldingMapSnapshotRole,
            _order: dreamvm_error::YieldingMapSnapshotOrder,
        ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
            if !matches!(self.value(map)?, MockValue::Map) {
                return Ok(None);
            }
            if self.opened_snapshot.is_some() {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            let snapshot = YieldingMapSnapshotId::from_resident_parts(
                NonZeroU64::new(2).unwrap(),
                0,
                NonZeroU64::MIN,
            );
            self.opened_snapshot = Some((snapshot, direction, role));
            Ok(Some(snapshot))
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            _local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            self.install_attempts += 1;
            match target {
                YieldingBuildTarget::Retained(root) => {
                    self.value(root)?;
                    self.values.insert(root, MockValue::Built);
                }
                YieldingBuildTarget::Return => self.returned = true,
            }
            Ok(())
        }

        fn install_return_root(
            &mut self,
            root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            self.value(root)?;
            self.returned = true;
            Ok(())
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            self.badarg = true;
            Ok(())
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    fn drive(
        continuation: &mut dyn YieldingBifContinuation,
        destination: &mut MockDestination,
    ) -> YieldingResumeTerminal {
        loop {
            let mut context = YieldingResumeContext::new(destination);
            let step = continuation.resume(&mut context).unwrap();
            let terminal = context.into_terminal();
            if matches!(step, YieldingBifStep::Complete { .. }) {
                return terminal;
            }
        }
    }

    #[test]
    fn selected_encode_and_decode_publish_only_through_destination_terminals() {
        let roots = [
            MockDestination::root(0),
            MockDestination::root(1),
            MockDestination::root(2),
        ];
        let mut encode_destination =
            MockDestination::new([MockValue::Number(42), MockValue::Nil, MockValue::Nil]);
        let mut encode = Box::new(JiffySeed {
            operation: Operation::Encode,
            options_argument: None,
        })
        .bind(&roots, &[])
        .unwrap();
        assert_eq!(
            drive(encode.as_mut(), &mut encode_destination),
            YieldingResumeTerminal::Returned
        );
        assert!(encode_destination.returned);

        let mut decode_destination = MockDestination::new([
            MockValue::Binary(b"42".to_vec()),
            MockValue::Nil,
            MockValue::Nil,
        ]);
        let mut decode = Box::new(JiffySeed {
            operation: Operation::Decode,
            options_argument: None,
        })
        .bind(&roots, &[])
        .unwrap();
        assert_eq!(
            drive(decode.as_mut(), &mut decode_destination),
            YieldingResumeTerminal::Returned
        );
        assert!(decode_destination.returned);
        assert!(decode_destination.install_attempts >= 2);
    }

    #[test]
    fn selected_map_encode_yields_for_source_free_snapshot_progress() {
        let roots = [
            MockDestination::root(0),
            MockDestination::root(1),
            MockDestination::root(2),
        ];
        let mut destination =
            MockDestination::new([MockValue::Map, MockValue::Nil, MockValue::Nil]);
        let mut continuation = Box::new(JiffySeed {
            operation: Operation::Encode,
            options_argument: None,
        })
        .bind(&roots, &[])
        .unwrap();

        {
            let mut context = YieldingResumeContext::new(&mut destination);
            assert!(matches!(
                continuation.resume(&mut context).unwrap(),
                YieldingBifStep::Yielded { reductions: 7 }
            ));
        }
        assert_eq!(destination.snapshot_steps, 1);
        assert!(matches!(
            destination.opened_snapshot,
            Some((
                _,
                YieldingMapSnapshotDirection::Reverse,
                YieldingMapSnapshotRole::Association
            ))
        ));

        assert_eq!(
            drive(continuation.as_mut(), &mut destination),
            YieldingResumeTerminal::Returned
        );
        assert_eq!(destination.snapshot_steps, 2);
        assert!(destination.returned);
    }

    #[test]
    fn malformed_option_installs_one_badarg_terminal_without_running_encoder() {
        let roots = [
            MockDestination::root(0),
            MockDestination::root(1),
            MockDestination::root(2),
            MockDestination::root(3),
        ];
        let mut destination = MockDestination::new([
            MockValue::Number(42),
            MockValue::Atom(erly_symbols::Atom::known("invalid_option")),
            MockValue::Nil,
            MockValue::Nil,
        ]);
        let mut continuation = Box::new(JiffySeed {
            operation: Operation::Encode,
            options_argument: Some(1),
        })
        .bind(&roots, &[])
        .unwrap();
        assert_eq!(
            drive(continuation.as_mut(), &mut destination),
            YieldingResumeTerminal::Raised
        );
        assert!(destination.badarg);
        assert!(!destination.returned);
        assert_eq!(destination.install_attempts, 0);
    }

    #[test]
    fn dropping_between_slices_publishes_nothing_and_leaves_process_roots_owned() {
        let roots = [
            MockDestination::root(0),
            MockDestination::root(1),
            MockDestination::root(2),
        ];
        let mut document = vec![b' '; DEFAULT_BYTES_PER_RED as usize * REDUCTIONS_PER_SLICE + 1];
        document.push(b'0');
        let mut destination =
            MockDestination::new([MockValue::Binary(document), MockValue::Nil, MockValue::Nil]);
        let roots_before = destination.values.len();
        let mut continuation = Box::new(JiffySeed {
            operation: Operation::Decode,
            options_argument: None,
        })
        .bind(&roots, &[])
        .unwrap();

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { .. }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        drop(continuation);

        assert_eq!(destination.values.len(), roots_before);
        assert!(!destination.returned);
        assert!(!destination.badarg);
        assert_eq!(destination.install_attempts, 1);
    }

    #[test]
    fn young_cursor_decode_and_encode_handle_return_maps_dedupe_trailer_and_bigint() {
        use core::cell::RefCell;
        use dreamvm_bif_traits::{
            NativeCallBackend, NativeCallBackendRejection, NativeCallBrand, NativeOutcome,
            NativeYoungCursorContext, NativeYoungCursorOutcome, NativeYoungCursorPrepare,
            NativeYoungCursorWriter, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope,
            TermScopeBackend,
        };
        use dreamvm_term::{
            AtomIndex, ExecutionWord, RegionSetOwner, RegionSetPinnedTerm, RegionSetSegmentState,
            RegionSetTermBuildRejection, SchedulerTermLease, VmIdentityDomain,
            VmIdentityRuntimeOwner,
        };

        struct OwnerArgs<'a> {
            owner: RefCell<RegionSetOwner>,
            lease: &'a SchedulerTermLease,
            args: Vec<ExecutionWord>,
        }
        impl TermScopeBackend for OwnerArgs<'_> {
            fn argument_count(&self) -> usize {
                self.args.len()
            }
            fn with_argument(
                &self,
                index: usize,
                visitor: &mut dyn RegionTermRefVisitor,
            ) -> Result<(), dreamvm_bif_traits::BifArgAccessRejection> {
                let word = self.args.get(index).copied().ok_or(
                    dreamvm_bif_traits::BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.args.len(),
                    },
                )?;
                self.owner
                    .borrow()
                    .with_term_ref(self.lease, word, |value| visitor.visit(value))
                    .map_err(dreamvm_bif_traits::BifArgAccessRejection::Resident)
            }
            fn with_argument_pair(
                &self,
                left: usize,
                right: usize,
                visitor: &mut dyn RegionTermRefPairVisitor,
            ) -> Result<(), dreamvm_bif_traits::BifArgAccessRejection> {
                let lw = *self.args.get(left).ok_or(
                    dreamvm_bif_traits::BifArgAccessRejection::OutOfRange {
                        index: left,
                        len: self.args.len(),
                    },
                )?;
                let rw = *self.args.get(right).ok_or(
                    dreamvm_bif_traits::BifArgAccessRejection::OutOfRange {
                        index: right,
                        len: self.args.len(),
                    },
                )?;
                self.owner
                    .borrow()
                    .with_term_ref(self.lease, lw, |l| {
                        self.owner
                            .borrow()
                            .with_term_ref(self.lease, rw, |r| visitor.visit(l, r))
                    })
                    .map_err(dreamvm_bif_traits::BifArgAccessRejection::Resident)?
                    .map_err(dreamvm_bif_traits::BifArgAccessRejection::Resident)
            }
            fn argument_structural_len(
                &self,
                _index: usize,
            ) -> Result<u32, dreamvm_bif_traits::BifArgAccessRejection> {
                Err(dreamvm_bif_traits::BifArgAccessRejection::BackendInvariant)
            }
        }

        #[derive(Default)]
        struct CursorBackend {
            writer: Option<Box<dyn NativeYoungCursorWriter>>,
            plan: Option<dreamvm_term::PreparedTermBuildPlan>,
            without_cursor: bool,
        }
        impl CursorBackend {
            fn take_plan(&mut self) -> dreamvm_term::PreparedTermBuildPlan {
                if let Some(writer) = self.writer.take() {
                    let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
                        panic!("completed cursor retains its result plan");
                    };
                    plan
                } else {
                    self.plan.take().expect("native build installed")
                }
            }
        }
        impl NativeCallBackend for CursorBackend {
            fn retain_pin(
                &mut self,
                _: RegionSetPinnedTerm,
            ) -> Result<usize, NativeCallBackendRejection> {
                Err(NativeCallBackendRejection::Invariant)
            }
            fn install_return_term(&mut self, _: RegionSetPinnedTerm) -> bool {
                false
            }
            fn install_return_argument(&mut self, _: usize) -> bool {
                false
            }
            fn supports_young_cursor(&self) -> bool {
                !self.without_cursor
            }
            fn install_return_young_cursor(
                &mut self,
                writer: Box<dyn NativeYoungCursorWriter>,
            ) -> bool {
                if self.writer.is_some() {
                    return false;
                }
                self.writer = Some(writer);
                true
            }
            fn install_return_build(
                &mut self,
                _: &[usize],
                _: Vec<usize>,
                plan: dreamvm_term::PreparedTermBuildPlan,
            ) -> Result<(), NativeCallBackendRejection> {
                assert!(self.writer.is_none() && self.plan.is_none());
                self.plan = Some(plan);
                Ok(())
            }
            fn reductions_remaining(&self) -> u32 {
                100
            }
            fn install_exception(
                &mut self,
                _: dreamvm_bif_traits::ExceptionSpec,
                _: Option<RegionSetPinnedTerm>,
            ) -> bool {
                false
            }
        }

        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let intern_name = |name: &str| -> AtomIndex { dreamvm_term::atom_registry::intern(name) };
        let mut owner = RegionSetOwner::new_with_capacity(&lease, 8192, 64).unwrap();

        let build_word = |owner: &mut RegionSetOwner,
                          lease: &SchedulerTermLease,
                          intern: &dyn Fn(&str) -> AtomIndex,
                          plan: dreamvm_term::PreparedTermBuildPlan| {
            let prepared = plan
                .prepare_same_vm_process_term_build(
                    |atom: erly_symbols::Atom| {
                        Ok::<_, core::convert::Infallible>(intern(atom.as_str()))
                    },
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                )
                .unwrap();
            owner
                .install_prepared_term_build(
                    lease,
                    Box::new([]),
                    dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                    prepared,
                )
                .unwrap()
                .exported_root
        };

        // A 23,501-byte single-slice array completes even near turn exhaustion.
        // Its event count also exceeds 4,000, while byte work stays bounded.
        let document = format!("[{}]", vec!["1000"; 4700].join(","));
        assert_eq!(document.len(), 23_501);
        let extra = slice_reductions(document.len(), DEFAULT_BYTES_PER_RED) - 10;
        for without_cursor in [false, true] {
            let mut owner = RegionSetOwner::new_with_capacity(&lease, 65536, 64).unwrap();
            let input = build_word(
                &mut owner,
                &lease,
                &intern_name,
                dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let binary =
                        builder.binary(OwnedBinaryBytes::from_vec(document.as_bytes().to_vec()))?;
                    builder.select_result(binary)
                })
                .unwrap(),
            );
            let options = build_word(
                &mut owner,
                &lease,
                &intern_name,
                dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let name = builder.atom(erly_symbols::Atom::known("bytes_per_red"))?;
                    let count = builder.small(1)?;
                    let option = builder.tuple(&[name, count])?;
                    let nil = builder.nil()?;
                    let list = builder.cons(option, nil)?;
                    builder.select_result(list)
                })
                .unwrap(),
            );
            let mut input_args = OwnerArgs {
                owner: RefCell::new(owner),
                lease: &lease,
                args: vec![input, options],
            };
            let mut backend = CursorBackend {
                without_cursor,
                ..CursorBackend::default()
            };
            {
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input_args));
                let mut call = NativeCall::from_backend(&brand, &mut backend);
                assert_eq!(call.reductions_remaining(), 100);
                try_fast_decode(&mut call, args, false).expect("single-slice fast decode");
                assert_eq!(call.reductions_remaining(), 0);
                assert_eq!(call.take_extra_reductions(), extra);
                assert_eq!(call.take_extra_reductions(), 0);
            }
            assert_eq!(backend.writer.is_some(), !without_cursor);
            let decoded = build_word(
                &mut input_args.owner.borrow_mut(),
                &lease,
                &intern_name,
                backend.take_plan(),
            );
            {
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input_args));
                let mut call = NativeCall::from_backend(&brand, &mut backend);
                assert!(matches!(
                    bif_decode2_selected_inner(&mut call, args),
                    NativeOutcome::YieldingBifStart(_)
                ));
                assert_eq!(call.take_extra_reductions(), 0);
            }
            assert!(backend.writer.is_none() && backend.plan.is_none());
            input_args.args[0] = decoded;
            {
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input_args));
                let mut call = NativeCall::from_backend(&brand, &mut backend);
                assert_eq!(call.reductions_remaining(), 100);
                try_fast_encode(&mut call, args, false).expect("single-slice fast encode");
                assert_eq!(call.reductions_remaining(), 0);
                assert_eq!(call.take_extra_reductions(), extra);
                assert_eq!(call.take_extra_reductions(), 0);
            }
            assert_eq!(backend.writer.is_some(), !without_cursor);
            let encoded = build_word(
                &mut input_args.owner.borrow_mut(),
                &lease,
                &intern_name,
                backend.take_plan(),
            );
            input_args
                .owner
                .borrow()
                .with_term_ref(&lease, encoded, |term| {
                    assert_eq!(
                        term.with_binary_bytes(|bytes| bytes.to_vec())
                            .unwrap()
                            .unwrap(),
                        document.as_bytes()
                    );
                })
                .unwrap();
            {
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input_args));
                let mut call = NativeCall::from_backend(&brand, &mut backend);
                assert!(matches!(
                    bif_encode2_selected_inner(&mut call, args),
                    NativeOutcome::YieldingBifStart(_)
                ));
                assert_eq!(call.take_extra_reductions(), 0);
            }
            assert!(backend.writer.is_none() && backend.plan.is_none());
        }

        let json_bytes =
            br#"{"a":1,"b":[true,null,"hello\n",3.5],"a":2,"big":123456789012345678901234567890}  tail"#
                .to_vec();
        let input_word = build_word(
            &mut owner,
            &lease,
            &intern_name,
            dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                let bin = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(json_bytes))?;
                builder.select_result(bin)
            })
            .unwrap(),
        );
        let opts_word = build_word(
            &mut owner,
            &lease,
            &intern_name,
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let rm = builder.atom(erly_symbols::Atom::known("return_maps"))?;
                let rt = builder.atom(erly_symbols::Atom::known("return_trailer"))?;
                let nil_b = builder.nil()?;
                let c2 = builder.cons(rt, nil_b)?;
                let c1 = builder.cons(rm, c2)?;
                builder.select_result(c1)
            })
            .unwrap(),
        );

        let args_owner = OwnerArgs {
            owner: RefCell::new(owner),
            lease: &lease,
            args: vec![input_word, opts_word],
        };
        let mut backend = CursorBackend::default();
        {
            let brand = NativeCallBrand::new();
            let scope = TermScope::from_backend(&brand, &args_owner);
            let args = BifArgs::from_scope(scope);
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            let outcome =
                try_fast_decode(&mut call, args, true).expect("fast decode uses YoungCursor");
            let _: NativeOutcome<'_> = outcome;
        }
        let mut writer = backend.writer.expect("YoungCursor writer installed");
        let mut owner = args_owner.owner.into_inner();
        let nil = owner.nil_word();
        let empty_tuple = owner.empty_tuple_word();
        let mut noop_flat =
            |_: ExecutionWord, _: &mut [ExecutionWord; 32], _: &mut [ExecutionWord; 32]| None;
        let mut prep = NativeYoungCursorPrepare {
            args: &[input_word, opts_word],
            nil,
            flat_map_entries: &mut noop_flat,
            flat_map_exact_entries: &mut |_, _, _| None,
        };
        assert!(writer.prepare(&mut prep));
        let (cursor_outcome, report) = {
            let mut seg_state = RegionSetSegmentState::default();
            let mut seg = owner.open_segment(&mut seg_state);
            seg.with_young_cursor(|cursor| {
                let mut intern_cb =
                    |name: &str| Ok::<_, RegionSetTermBuildRejection>(intern_name(name));
                let mut ctx = NativeYoungCursorContext {
                    cursor,
                    args: &[input_word, opts_word],
                    nil,
                    empty_tuple,
                    intern_atom: &mut intern_cb,
                };
                writer.write(&mut ctx)
            })
            .unwrap()
            .unwrap()
        };
        assert!(
            report.physical_words <= writer.capacity_hint().0,
            "the mixed document hint covers inline integer storage"
        );
        let NativeYoungCursorOutcome::Return { word: decoded, .. } = cursor_outcome else {
            panic!("expected direct YoungCursor return from jiffy decode");
        };

        // Exhaust a second cursor after direct success. The same completed
        // parse must still produce a source-free fallback plan after rollback.
        {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            while cursor.alloc_cons(nil, nil).is_ok() {}
            let mut intern_cb =
                |name: &str| Ok::<_, RegionSetTermBuildRejection>(intern_name(name));
            assert!(matches!(
                writer.write(&mut NativeYoungCursorContext {
                    cursor: &mut cursor,
                    args: &[input_word, opts_word],
                    nil,
                    empty_tuple,
                    intern_atom: &mut intern_cb,
                }),
                Err(dreamvm_term::YoungAllocError::OutOfSpace { .. })
            ));
        }
        let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
            panic!("the original completed document retains a fallback build");
        };
        let mut fallback_owner = RegionSetOwner::new_with_capacity(&lease, 8192, 64).unwrap();
        let fallback = build_word(&mut fallback_owner, &lease, &intern_name, plan);
        let mut extracted_map = nil;
        for (read_owner, result) in [(&owner, decoded), (&fallback_owner, fallback)] {
            read_owner
                .with_term_ref(&lease, result, |term| {
                    term.with_tuple(|t| {
                        assert_eq!(t.arity(), 3);
                        let tail = t
                            .with_element(2, |e| e.with_binary_bytes(|b| b.to_vec()))
                            .unwrap()
                            .unwrap();
                        assert_eq!(tail.as_deref(), Some(b"tail".as_slice()));
                        t.with_element(1, |m| {
                            assert_eq!(
                                m.class().unwrap(),
                                dreamvm_term::LexicalTermClass::Map { pairs: 3 }
                            );
                        })
                        .unwrap();
                    })
                    .unwrap();
                })
                .unwrap();
        }
        {
            let mut seg_state = RegionSetSegmentState::default();
            let seg = owner.open_segment(&mut seg_state);
            assert!(
                seg.project_tuple_element_into(decoded, 1, &mut extracted_map)
                    .unwrap()
            );
        }

        let enc_owner = OwnerArgs {
            owner: RefCell::new(owner),
            lease: &lease,
            args: vec![extracted_map],
        };
        let mut enc_backend = CursorBackend::default();
        {
            let brand = NativeCallBrand::new();
            let scope = TermScope::from_backend(&brand, &enc_owner);
            let args = BifArgs::from_scope(scope);
            let mut call = NativeCall::from_backend(&brand, &mut enc_backend);
            try_fast_encode(&mut call, args, false).expect("fast encode uses YoungCursor");
        }
        let mut enc_writer = enc_backend
            .writer
            .expect("YoungCursor binary writer installed");
        let mut owner = enc_owner.owner.into_inner();
        let (enc_outcome, _) = {
            let mut seg_state = RegionSetSegmentState::default();
            let mut seg = owner.open_segment(&mut seg_state);
            seg.with_young_cursor(|cursor| {
                let mut intern_cb =
                    |name: &str| Ok::<_, RegionSetTermBuildRejection>(intern_name(name));
                let mut ctx = NativeYoungCursorContext {
                    cursor,
                    args: &[extracted_map],
                    nil,
                    empty_tuple,
                    intern_atom: &mut intern_cb,
                };
                enc_writer.write(&mut ctx)
            })
            .unwrap()
            .unwrap()
        };
        let NativeYoungCursorOutcome::Return { word: encoded, .. } = enc_outcome else {
            panic!("expected direct YoungCursor return from jiffy encode");
        };
        owner
            .with_term_ref(&lease, encoded, |term| {
                let bytes = term.with_binary_bytes(|b| b.to_vec()).unwrap().unwrap();
                let s = core::str::from_utf8(&bytes).unwrap();
                assert!(s.contains(r#""a":2"#), "encoded json: {s}");
                assert!(
                    s.contains(r#""big":123456789012345678901234567890"#),
                    "encoded json: {s}"
                );
                assert!(s.contains(r#""hello\n""#), "encoded json: {s}");
            })
            .unwrap();

        // HAMT maps need routing headers as well as key/value words.
        let document = format!(
            "{{{}}}",
            (0..80)
                .map(|n| format!("\"key{n}\":{n}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut map_owner = RegionSetOwner::new_with_capacity(&lease, 8192, 64).unwrap();
        let map_input = build_word(
            &mut map_owner,
            &lease,
            &intern_name,
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let binary = builder.binary(OwnedBinaryBytes::from_vec(document.into_bytes()))?;
                builder.select_result(binary)
            })
            .unwrap(),
        );
        let map_opts = build_word(
            &mut map_owner,
            &lease,
            &intern_name,
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let option = builder.atom(erly_symbols::Atom::known("return_maps"))?;
                let nil = builder.nil()?;
                let options = builder.cons(option, nil)?;
                builder.select_result(options)
            })
            .unwrap(),
        );
        let map_args = OwnerArgs {
            owner: RefCell::new(map_owner),
            lease: &lease,
            args: vec![map_input, map_opts],
        };
        let mut backend = CursorBackend::default();
        {
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &map_args));
            let mut call = NativeCall::from_backend(&brand, &mut backend);
            try_fast_decode(&mut call, args, true).expect("HAMT cursor recipe");
        }
        let mut writer = backend.writer.unwrap();
        let mut map_owner = map_args.owner.into_inner();
        let (outcome, report) = {
            let mut state = RegionSetSegmentState::default();
            map_owner
                .open_segment(&mut state)
                .with_young_cursor(|cursor| {
                    let mut intern = |name: &str| Ok(intern_name(name));
                    writer.write(&mut NativeYoungCursorContext {
                        cursor,
                        args: &[map_input, map_opts],
                        nil,
                        empty_tuple,
                        intern_atom: &mut intern,
                    })
                })
                .unwrap()
                .unwrap()
        };
        assert!(
            report.physical_words <= writer.capacity_hint().0,
            "HAMT hint includes routing words"
        );
        let NativeYoungCursorOutcome::Return { word, .. } = outcome else {
            panic!("HAMT cursor result");
        };
        map_owner
            .with_term_ref(&lease, word, |term| {
                assert_eq!(
                    term.class().unwrap(),
                    dreamvm_term::LexicalTermClass::Map { pairs: 80 }
                );
            })
            .unwrap();

        // Default EJSON keeps objects as tuple-wrapped proplists. Exercise the
        // completed parser through both the direct cursor and its fallback,
        // then compare the entire encoded document, including integer edges.
        let row = r#"{"id":1,"name":"user-1","active":true,"score":-576460752303423488,"tags":["alpha","beta","gamma"],"meta":{"rank":576460752303423487,"note":"n/a"},"empty":"","zero":0}"#;
        for document in [row.to_owned(), format!("[{}]", vec![row; 200].join(","))] {
            let mut decode_owner = RegionSetOwner::new_with_capacity(&lease, 233, 64).unwrap();
            let input = build_word(
                &mut decode_owner,
                &lease,
                &intern_name,
                dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let binary =
                        builder.binary(OwnedBinaryBytes::from_vec(document.as_bytes().to_vec()))?;
                    builder.select_result(binary)
                })
                .unwrap(),
            );
            let input_args = OwnerArgs {
                owner: RefCell::new(decode_owner),
                lease: &lease,
                args: vec![input],
            };
            let mut backend = CursorBackend::default();
            {
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input_args));
                let mut call = NativeCall::from_backend(&brand, &mut backend);
                try_fast_decode(&mut call, args, false).expect("default EJSON fast decode");
            }
            let mut writer = backend.writer.unwrap();
            let mut decode_owner = input_args.owner.into_inner();
            let sentinel = build_word(
                &mut decode_owner,
                &lease,
                &intern_name,
                dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let n = builder.small(42)?;
                    let tuple = builder.tuple(&[n])?;
                    builder.select_result(tuple)
                })
                .unwrap(),
            );
            let mut roots = [input, sentinel];
            for _ in 0..2 {
                decode_owner
                    .compact_stopped_roots(
                        &lease,
                        dreamvm_term::RegionSetCollectionKind::Minor,
                        &mut roots,
                    )
                    .unwrap();
            }
            assert!(decode_owner.generation_word_lens().1 > 0);
            let (words, cold) = writer.capacity_hint();
            let (roots, _) = decode_owner
                .ensure_young_cursor_capacity(&lease, Box::new(roots), words, cold, true)
                .unwrap();
            let input = roots[0];
            decode_owner
                .with_term_ref(&lease, roots[1], |term| {
                    assert_eq!(
                        term.with_tuple_element(0, |n| n.as_small()).unwrap(),
                        Some(Some(42))
                    );
                })
                .unwrap();
            let mut last = None;
            for _ in 0..if words >= 256 { 4 } else { 1 } {
                let (outcome, report) = {
                    let mut state = RegionSetSegmentState::default();
                    let mut segment = decode_owner.open_segment(&mut state);
                    segment
                        .with_young_cursor(|cursor| {
                            let mut intern = |name: &str| Ok(intern_name(name));
                            writer.write(&mut NativeYoungCursorContext {
                                cursor,
                                args: &[input],
                                nil,
                                empty_tuple,
                                intern_atom: &mut intern,
                            })
                        })
                        .unwrap()
                        .unwrap()
                };
                assert!(report.physical_words <= words);
                let NativeYoungCursorOutcome::Return { word: direct, .. } = outcome else {
                    panic!("direct EJSON result")
                };
                last = Some(direct);
            }
            let direct = last.unwrap();
            let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
                panic!("completed EJSON fallback plan")
            };
            let mut fallback_owner = RegionSetOwner::new_with_capacity(&lease, 65536, 64).unwrap();
            let fallback = build_word(&mut fallback_owner, &lease, &intern_name, plan);
            for (owner, value) in [(decode_owner, direct), (fallback_owner, fallback)] {
                let options = EncodeOptions::default();
                let mut state = FastEncodeState {
                    options: &options,
                    byte_limit: FAST_SLICE_BYTES_MAX,
                    nodes: 0,
                    out: Vec::with_capacity(4096),
                    cache: core::array::from_fn(|_| None),
                    cache_len: 0,
                };
                let input = OwnerArgs {
                    owner: RefCell::new(owner),
                    lease: &lease,
                    args: vec![value],
                };
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input));
                args.with_term_ref(0, |value| state.write_value(value, 0, 0))
                    .unwrap()
                    .unwrap();
                assert_eq!(state.out, document.as_bytes());
            }
        }

        // A shared value can later occupy a key position or a different
        // pretty indentation. Its cached bytes do not change either contract.
        for (invalid_key, invalid_value) in [(true, false), (false, true), (false, false)] {
            let mut owner = RegionSetOwner::new_with_capacity(&lease, 233, 8).unwrap();
            let root = build_word(
                &mut owner,
                &lease,
                &intern_name,
                dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let nil = builder.nil()?;
                    let key = builder.binary(OwnedBinaryBytes::from_vec(b"key".to_vec()))?;
                    let value = builder.small(1)?;
                    let value = builder.cons(value, nil)?;
                    let member = builder.tuple(&[key, value])?;
                    let members = builder.cons(member, nil)?;
                    let shared = builder.tuple(&[members])?;
                    let second = if invalid_key {
                        let value = builder.small(7)?;
                        let member = builder.tuple(&[shared, value])?;
                        let members = builder.cons(member, nil)?;
                        builder.tuple(&[members])?
                    } else if invalid_value {
                        member
                    } else {
                        builder.cons(shared, nil)?
                    };
                    let tail = builder.cons(second, nil)?;
                    let root = builder.cons(shared, tail)?;
                    builder.select_result(root)
                })
                .unwrap(),
            );
            let input = OwnerArgs {
                owner: RefCell::new(owner),
                lease: &lease,
                args: vec![root],
            };
            let options = EncodeOptions {
                pretty: !invalid_key && !invalid_value,
                ..EncodeOptions::default()
            };
            let mut reference = None;
            for cache_enabled in [false, true] {
                let mut state = FastEncodeState {
                    options: &options,
                    byte_limit: FAST_SLICE_BYTES_MAX,
                    nodes: 0,
                    out: Vec::new(),
                    cache: core::array::from_fn(|_| None),
                    cache_len: if cache_enabled {
                        0
                    } else {
                        FAST_ENCODE_CACHE_CAPACITY
                    },
                };
                let brand = NativeCallBrand::new();
                let args = BifArgs::from_scope(TermScope::from_backend(&brand, &input));
                let result = args
                    .with_term_ref(0, |value| state.write_value(value, 0, 0))
                    .unwrap();
                assert_eq!(result.is_err(), invalid_key || invalid_value);
                assert_eq!(state.cache_len, 0);
                assert!(state.cache.iter().all(Option::is_none));
                if let Some(reference) = &reference {
                    assert_eq!(&state.out, reference);
                } else {
                    reference = Some(state.out);
                }
            }
        }

        // Distinct real coordinates with the same initial bucket must remain
        // distinct cache entries, and both must be found past the collision.
        let mut owner = RegionSetOwner::new_with_capacity(&lease, 8192, 8).unwrap();
        let root = build_word(
            &mut owner,
            &lease,
            &intern_name,
            dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let mut tail = builder.nil()?;
                for index in 0..=FAST_ENCODE_CACHE_SLOTS {
                    let bytes = format!("collision-{index}").into_bytes();
                    let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                    tail = builder.cons(binary, tail)?;
                }
                builder.select_result(tail)
            })
            .unwrap(),
        );
        owner
            .with_term_ref(&lease, root, |term| {
                term.with_etf_encode_reader(|reader, mut cursor| {
                    let mut buckets: [Option<dreamvm_term::RegionSetEtfEncodeValue>;
                        FAST_ENCODE_CACHE_SLOTS] = core::array::from_fn(|_| None);
                    let (first, second) = loop {
                        let (head, tail, _) = reader
                            .etf_encode_list_cell(&cursor, false)
                            .unwrap()
                            .expect("more coordinates than cache buckets");
                        let bucket =
                            head.storage_identity_hash().unwrap() & (FAST_ENCODE_CACHE_SLOTS - 1);
                        if let Some(first) = &buckets[bucket] {
                            assert!(!reader.etf_encode_same_word(first, &head));
                            break (first.try_clone().unwrap(), head);
                        }
                        buckets[bucket] = Some(head);
                        cursor = tail;
                    };
                    let options = EncodeOptions::default();
                    let mut state = FastEncodeState {
                        options: &options,
                        byte_limit: FAST_SLICE_BYTES_MAX,
                        nodes: 0,
                        out: Vec::new(),
                        cache: core::array::from_fn(|_| None),
                        cache_len: 0,
                    };
                    state.write_binary(reader, &first, true).unwrap();
                    let first_output = state.out.clone();
                    state.write_binary(reader, &second, true).unwrap();
                    let second_output = state.out[first_output.len()..].to_vec();
                    assert_eq!(state.cache_len, 2);
                    assert!(
                        state
                            .copy_cached(reader, &first, FastEncodedContext::Value(0))
                            .unwrap()
                    );
                    assert!(
                        state
                            .copy_cached(reader, &second, FastEncodedContext::Text)
                            .unwrap()
                    );
                    let expected = [
                        first_output.as_slice(),
                        second_output.as_slice(),
                        first_output.as_slice(),
                        second_output.as_slice(),
                    ]
                    .concat();
                    assert_eq!(state.out, expected);
                })
                .unwrap();
            })
            .unwrap();
    }
}

#[cfg(test)]
mod cursor_fallback_tests {
    use super::*;

    #[test]
    fn stack_integer_writer_preserves_signed_decimal_boundaries() {
        for value in [
            i64::MIN,
            dreamvm_term::fixnum::FIXNUM_MIN,
            -10,
            -1,
            0,
            1,
            10,
            dreamvm_term::fixnum::FIXNUM_MAX,
            i64::MAX,
        ] {
            let mut output = Vec::new();
            write_small_integer(&mut output, value).unwrap();
            assert_eq!(output, value.to_string().as_bytes());
        }
    }

    #[test]
    fn young_cursor_fallback_prunes_duplicate_subtrees_and_budgets_whole_document() {
        use dreamvm_term::{RegionSetOwner, VmIdentityDomain, VmIdentityRuntimeOwner};
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        for as_map in [false, true] {
            let mut ops = Vec::new();
            ops.extend((0..3000).map(|_| FastDecodeOp::Int(0)));
            ops.push(FastDecodeOp::CloseArray(3000));
            let mut arena = vec![b'x'; 2000];
            arena[1999] = b'y';
            let key_a = StringSlice {
                start: 0,
                len: 1000,
            };
            let key_b = StringSlice {
                start: 1000,
                len: 1000,
            };
            ops.extend([
                FastDecodeOp::String(key_a),
                FastDecodeOp::Int(1),
                FastDecodeOp::Int(2),
                FastDecodeOp::CloseArray(2),
                FastDecodeOp::String(key_b),
                FastDecodeOp::Int(0),
                FastDecodeOp::String(key_a),
                FastDecodeOp::Int(3),
            ]);
            let keep = Some(vec![false, true, true]);
            ops.push(if as_map {
                FastDecodeOp::CloseMap { pairs: 3, keep }
            } else {
                FastDecodeOp::CloseProplist { pairs: 3, keep }
            });
            ops.push(FastDecodeOp::CloseArray(2));
            let writer = Box::new(JiffyDecodeYoungWriter {
                ops,
                arena,
                trailer: Vec::new(),
                null_atom: erly_symbols::Atom::known("null"),
                with_trailer: false,
                extra_reductions: 0,
                min_direct_words: 0,
                cold_slots: 0,
                inline_binary_count: 0,
                inline_binary_words: 0,
            });
            let NativeYoungCursorFallback::Build(plan) = writer.into_fallback() else {
                panic!("discarded compound values and long keys retain a complete plan");
            };
            let prepared = plan
                .prepare_same_vm_process_term_build(
                    |atom| {
                        Ok::<_, core::convert::Infallible>(
                            dreamvm_term::atom_registry::intern_atom(&atom),
                        )
                    },
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                )
                .unwrap();
            let mut owner = RegionSetOwner::new_with_capacity(&lease, 16384, 64).unwrap();
            let word = owner
                .install_prepared_term_build(
                    &lease,
                    Box::new([]),
                    dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
                    prepared,
                )
                .unwrap()
                .exported_root;
            owner
                .with_term_ref(&lease, word, |value| {
                    assert_eq!(value.bounded_structural_len(4).unwrap(), 2)
                })
                .unwrap();
        }
    }
}
