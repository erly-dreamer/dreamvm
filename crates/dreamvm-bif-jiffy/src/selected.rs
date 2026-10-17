//! Selected process-owned jiffy continuations.
//!
//! Every process value remains in the scheduler's yielding root slab. The
//! continuations retain only opaque root identities, JSON bytes, scalar
//! options, and parser state.

use std::io::Write as _;

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotRole,
    YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::{OwnedBinaryBytes, RegionSetNumber};
use num_bigint::BigInt as NumBigInt;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

const DEFAULT_BYTES_PER_RED: u32 = 10;
const REDUCTIONS_PER_SLICE: usize = 4_000;

/// Write a float in jiffy's bundled Ryu layout: shortest round-trip digits
/// that always carry a decimal point or exponent, with `-0.0` written as `0.0`.
fn write_float(out: &mut Vec<u8>, value: f64) -> std::io::Result<()> {
    let value = if value == 0.0 { 0.0 } else { value };
    out.write_all(dreamvm_term::format_float(value).as_bytes())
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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(JiffySeed::start(Operation::Decode, Some(1)))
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
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            return_maps: false,
            return_trailer: false,
            dedupe_keys: false,
            bytes_per_red: DEFAULT_BYTES_PER_RED,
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
    target: OptionTarget<'_>,
) -> Result<OptionProgress, YieldingResumeFailure> {
    let head = match context.pop_list_root(cursor)? {
        YieldingListCell::Cons { head } => head,
        YieldingListCell::Nil => {
            context.release_root(cursor)?;
            return Ok(OptionProgress::Done);
        }
        YieldingListCell::Improper => {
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

fn positive_small_u32(
    context: &mut YieldingResumeContext<'_>,
    value: YieldingRootId,
) -> Result<Option<u32>, YieldingResumeFailure> {
    Ok(context
        .small_integer(value)?
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value != 0))
}

fn parse_tuple_option(
    context: &mut YieldingResumeContext<'_>,
    name: &str,
    value: YieldingRootId,
    target: OptionTarget<'_>,
) -> Result<bool, YieldingResumeFailure> {
    match (name, target) {
        ("bytes_per_red" | "bytes_per_iter", OptionTarget::Encode(options)) => {
            let Some(value) = positive_small_u32(context, value)? else {
                return Ok(false);
            };
            options.bytes_per_red = value;
            Ok(true)
        }
        ("bytes_per_red" | "bytes_per_iter", OptionTarget::Decode(options, _)) => {
            let Some(value) = positive_small_u32(context, value)? else {
                return Ok(false);
            };
            options.bytes_per_red = value;
            Ok(true)
        }
        ("null_term", OptionTarget::Decode(_, null_term)) => {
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
        let text = if self.options.force_utf8 {
            std::borrow::Cow::Owned(String::from_utf8_lossy(bytes).into_owned())
        } else {
            std::borrow::Cow::Borrowed(std::str::from_utf8(bytes).map_err(|_| ())?)
        };
        self.out.push(b'"');
        for character in text.chars() {
            match character {
                '"' => self.out.extend_from_slice(br#"\""#),
                '\\' => self.out.extend_from_slice(br#"\\"#),
                '/' if self.options.escape_forward_slashes => self.out.extend_from_slice(br#"\/"#),
                '\u{08}' => self.out.extend_from_slice(br#"\b"#),
                '\u{0c}' => self.out.extend_from_slice(br#"\f"#),
                '\n' => self.out.extend_from_slice(br#"\n"#),
                '\r' => self.out.extend_from_slice(br#"\r"#),
                '\t' => self.out.extend_from_slice(br#"\t"#),
                value if value < '\u{20}' || (self.options.uescape && !value.is_ascii()) => {
                    for unit in value.encode_utf16(&mut [0; 2]) {
                        write!(self.out, "\\u{unit:04x}").expect("writing to Vec cannot fail");
                    }
                }
                value => {
                    let mut buffer = [0; 4];
                    self.out
                        .extend_from_slice(value.encode_utf8(&mut buffer).as_bytes());
                }
            }
        }
        self.out.push(b'"');
        Ok(())
    }

    fn copy_binary(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<Option<Vec<u8>>, YieldingResumeFailure> {
        let Some(len) = context.binary_len(root)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        bytes.resize(len, 0);
        if !context.copy_binary_window(root, 0, &mut bytes)? {
            return Err(YieldingResumeFailure::Projection);
        }
        Ok(Some(bytes))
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
                RegionSetNumber::Small(value) => write!(self.out, "{value}"),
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
        if let Some(bytes) = self.copy_binary(context, root)? {
            if self.write_string(&bytes).is_err() {
                return Ok(false);
            }
            context.release_root(root)?;
            return Ok(true);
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
                        RegionSetNumber::Small(value) => write!(self.out, "{value}"),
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
                if let Some(bytes) = self.copy_binary(context, root)? {
                    if self.write_string(&bytes).is_err() {
                        return Self::raise_invalid(context, "invalid_string", root).map(Some);
                    }
                    context.release_root(root)?;
                    return Ok(None);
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
                    let mut bytes = Vec::new();
                    bytes
                        .try_reserve_exact(take)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    bytes.resize(take, 0);
                    if !context.copy_binary_window(piece.root, piece.offset, &mut bytes)? {
                        return Err(YieldingResumeFailure::Projection);
                    }
                    self.out.extend_from_slice(&bytes);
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

#[derive(Clone, Debug)]
enum HostJson {
    Null,
    Bool(bool),
    String(Vec<u8>),
    Number(String),
    Array(Vec<HostJson>),
    Object(Vec<(Vec<u8>, HostJson)>),
}

impl<'de> Deserialize<'de> for HostJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct HostJsonVisitor;

        impl<'de> Visitor<'de> for HostJsonVisitor {
            type Value = HostJson;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("one JSON value")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(HostJson::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(HostJson::Number(value.to_string()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(HostJson::Number(value.to_string()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(HostJson::Number(value.to_string()))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(HostJson::String(value.as_bytes().to_vec()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(HostJson::String(value.into_bytes()))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(HostJson::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(HostJson::Null)
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(value) = sequence.next_element()? {
                    values.push(value);
                }
                Ok(HostJson::Array(values))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, HostJson>()? {
                    values.push((key.into_bytes(), value));
                }
                if values.len() == 1
                    && values[0].0 == b"$serde_json::private::Number"
                    && let HostJson::String(number) = &values[0].1
                {
                    return String::from_utf8(number.clone())
                        .map(HostJson::Number)
                        .map_err(serde::de::Error::custom);
                }
                Ok(HostJson::Object(values))
            }
        }

        deserializer.deserialize_any(HostJsonVisitor)
    }
}

enum MaterializeTask {
    Value(HostJson),
    Array(usize),
    Object(usize),
    Map(usize),
}

struct DecodeContinuation {
    options_cursor: Option<YieldingRootId>,
    options: DecodeOptions,
    nil_factory: YieldingRootId,
    null_term: YieldingRootId,
    input: Option<YieldingRootId>,
    flatten: Vec<IodataPiece>,
    bytes: Vec<u8>,
    scanned: usize,
    trailer: Vec<u8>,
    materialize: Vec<MaterializeTask>,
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
            input: Some(input),
            flatten: Vec::new(),
            bytes: Vec::new(),
            scanned: 0,
            trailer: Vec::new(),
            materialize: Vec::new(),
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
                    context.raise_error(&[], |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let reason = builder.atom(erly_symbols::Atom::known("function_clause"))?;
                        builder.select_result(reason)
                    })?;
                    return Ok(Some(YieldingBifStep::Complete { reductions: 1 }));
                }
            }
        }
        Ok(Some(YieldingBifStep::Yielded {
            reductions: self.reductions(self.bytes.len() - start),
        }))
    }

    // Jiffy reports a malformed literal at its first byte, including an
    // incomplete literal at EOF. Serde reports the byte where recognition
    // fails, so recover only this fixed-size token from that exact location.
    fn literal_fault_position(bytes: &[u8], error: &serde_json::Error) -> Option<usize> {
        let message = error.to_string();
        if !message.starts_with("expected ident")
            && !message.starts_with("EOF while parsing a value")
        {
            return None;
        }
        let mut line = 1;
        let mut line_start = 0;
        for (index, byte) in bytes.iter().enumerate() {
            if line == error.line() {
                break;
            }
            if *byte == b'\n' {
                line += 1;
                line_start = index + 1;
            }
        }
        let consumed = line_start.checked_add(error.column())?.min(bytes.len());
        let fault = if error.is_eof() {
            consumed
        } else {
            consumed.checked_sub(1)?
        };
        for start in (fault.saturating_sub(4)..fault).rev() {
            let expected: &[u8] = match bytes[start] {
                b't' => b"true",
                b'f' => b"false",
                b'n' => b"null",
                _ => continue,
            };
            let prefix = &bytes[start..fault];
            if prefix.len() < expected.len()
                && expected.starts_with(prefix)
                && (error.is_eof() || bytes.get(fault) != expected.get(prefix.len()))
            {
                return Some(start + 1);
            }
        }
        None
    }

    fn parse(&mut self) -> Result<(), (usize, &'static str)> {
        let mut stream = serde_json::Deserializer::from_slice(&self.bytes).into_iter::<HostJson>();
        let value = match stream.next() {
            Some(Ok(value)) => value,
            Some(Err(error)) => {
                if let Some(position) = Self::literal_fault_position(&self.bytes, &error) {
                    return Err((position, "invalid_literal"));
                }
                let kind = if error.is_eof() {
                    "truncated_json"
                } else if error.to_string().contains("string") {
                    "invalid_string"
                } else if error.to_string().contains("number") {
                    "invalid_number"
                } else {
                    "invalid_json"
                };
                return Err((stream.byte_offset().saturating_add(1), kind));
            }
            None => return Err((1, "truncated_json")),
        };
        let offset = stream.byte_offset();
        if self.options.return_trailer {
            self.trailer.extend_from_slice(&self.bytes[offset..]);
        } else if self.bytes[offset..]
            .iter()
            .any(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return Err((offset.saturating_add(1), "invalid_trailing_data"));
        }
        self.materialize.push(MaterializeTask::Value(value));
        self.parsed = true;
        Ok(())
    }

    fn new_target(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        context.retain_root(self.nil_factory)
    }

    fn build_scalar(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        value: &HostJson,
    ) -> Result<(), YieldingResumeFailure> {
        match value {
            HostJson::Null => {
                self.results.push(context.retain_root(self.null_term)?);
            }
            HostJson::Bool(value) => {
                let target = self.new_target(context)?;
                let result = context.replace_root(target, &[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.atom(erly_symbols::Atom::known(if *value {
                        "true"
                    } else {
                        "false"
                    }))?;
                    builder.select_result(value)
                });
                if let Err(error) = result {
                    context.release_root(target)?;
                    return Err(error);
                }
                self.results.push(target);
            }
            HostJson::String(bytes) => {
                let mut retained = Vec::new();
                retained
                    .try_reserve_exact(bytes.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                retained.extend_from_slice(bytes);
                let target = self.new_target(context)?;
                let result = context.replace_root(target, &[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.binary(OwnedBinaryBytes::from_vec(retained))?;
                    builder.select_result(value)
                });
                if let Err(error) = result {
                    context.release_root(target)?;
                    return Err(error);
                }
                self.results.push(target);
            }
            HostJson::Number(number) => {
                let target = self.new_target(context)?;
                if number.contains(['.', 'e', 'E']) {
                    let value = number
                        .parse::<f64>()
                        .map_err(|_| YieldingResumeFailure::Projection)?;
                    let result = context.replace_root(target, &[], move |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let value = builder.float(value)?;
                        builder.select_result(value)
                    });
                    if let Err(error) = result {
                        context.release_root(target)?;
                        return Err(error);
                    }
                } else {
                    let value = number
                        .parse::<NumBigInt>()
                        .map_err(|_| YieldingResumeFailure::Projection)?;
                    let result = context.replace_root(target, &[], move |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let value = builder.bigint(value)?;
                        builder.select_result(value)
                    });
                    if let Err(error) = result {
                        context.release_root(target)?;
                        return Err(error);
                    }
                }
                self.results.push(target);
            }
            HostJson::Array(values) => {
                let count = values.len();
                self.materialize.push(MaterializeTask::Array(count));
                self.materialize
                    .extend(values.iter().rev().cloned().map(MaterializeTask::Value));
            }
            HostJson::Object(pairs) => {
                let mut pairs = pairs.clone();
                if self.options.dedupe_keys {
                    let mut seen = std::collections::HashSet::new();
                    pairs = pairs
                        .into_iter()
                        .rev()
                        .filter(|(key, _)| seen.insert(key.clone()))
                        .collect();
                    pairs.reverse();
                }
                let count = pairs.len();
                self.materialize.push(if self.options.return_maps {
                    MaterializeTask::Map(count)
                } else {
                    MaterializeTask::Object(count)
                });
                for (key, value) in pairs.into_iter().rev() {
                    self.materialize.push(MaterializeTask::Value(value));
                    self.materialize
                        .push(MaterializeTask::Value(HostJson::String(key)));
                }
            }
        }
        Ok(())
    }

    fn copy_results(&self, count: usize) -> Result<Vec<YieldingRootId>, YieldingResumeFailure> {
        if count > self.results.len() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(count)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        roots.extend_from_slice(&self.results[self.results.len() - count..]);
        Ok(roots)
    }

    fn materialize_task(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        task: &MaterializeTask,
    ) -> Result<(), YieldingResumeFailure> {
        match task {
            MaterializeTask::Value(value) => self.build_scalar(context, value),
            MaterializeTask::Array(count) => {
                let roots = self.copy_results(*count)?;
                let target = self.new_target(context)?;
                let result = context.replace_root(target, &roots, |builder, local| {
                    let mut tail = builder.nil()?;
                    for index in (0..local.len()).rev() {
                        let value = builder.existing(local.get(index).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        tail = builder.cons(value, tail)?;
                    }
                    builder.select_result(tail)
                });
                if let Err(error) = result {
                    context.release_root(target)?;
                    return Err(error);
                }
                self.results.truncate(self.results.len() - roots.len());
                for root in &roots {
                    context.release_root(*root)?;
                }
                self.results.push(target);
                Ok(())
            }
            MaterializeTask::Object(count) => {
                let roots = self.copy_results(count.saturating_mul(2))?;
                let target = self.new_target(context)?;
                let count = *count;
                let result = context.replace_root(target, &roots, move |builder, local| {
                    let mut tail = builder.nil()?;
                    for pair in (0..count).rev() {
                        let key = builder.existing(local.get(pair * 2).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let value = builder.existing(local.get(pair * 2 + 1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let member = builder.tuple(&[key, value])?;
                        tail = builder.cons(member, tail)?;
                    }
                    let object = builder.tuple(&[tail])?;
                    builder.select_result(object)
                });
                if let Err(error) = result {
                    context.release_root(target)?;
                    return Err(error);
                }
                self.results.truncate(self.results.len() - roots.len());
                for root in &roots {
                    context.release_root(*root)?;
                }
                self.results.push(target);
                Ok(())
            }
            MaterializeTask::Map(count) => {
                let roots = self.copy_results(count.saturating_mul(2))?;
                let target = self.new_target(context)?;
                let pairs: Vec<_> = roots
                    .chunks_exact(2)
                    .map(|pair| (pair[0], pair[1]))
                    .collect();
                if let Err(error) = context.replace_root_with_canonical_map(target, &pairs) {
                    context.release_root(target)?;
                    return Err(error);
                }
                self.results.truncate(self.results.len() - roots.len());
                self.results.push(target);
                Ok(())
            }
        }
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
        if !self.parsed {
            if self.scanned < self.bytes.len() {
                let limit =
                    (self.options.bytes_per_red as usize).saturating_mul(REDUCTIONS_PER_SLICE);
                let scanned = (self.bytes.len() - self.scanned).min(limit);
                self.scanned += scanned;
                if self.scanned < self.bytes.len() {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions(scanned),
                    });
                }
            }
            if let Err((position, kind)) = self.parse() {
                return Self::raise_fault(context, position, kind);
            }
        }
        for completed in 0..REDUCTIONS_PER_SLICE {
            let Some(task) = self.materialize.pop() else {
                let [result] = self.results.as_slice() else {
                    return Err(YieldingResumeFailure::BackendInvariant);
                };
                let result = *result;
                if self.options.return_trailer {
                    let trailer = try_clone_bytes(&self.trailer)?;
                    context.return_term(&[result], move |builder, roots| {
                        let result = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let trailer = builder.binary(OwnedBinaryBytes::from_vec(trailer))?;
                        let tuple = builder.tuple(&[result, trailer])?;
                        builder.select_result(tuple)
                    })?;
                    self.trailer.clear();
                } else {
                    context.return_root(result)?;
                }
                return Ok(YieldingBifStep::Complete {
                    reductions: u32::try_from(completed).unwrap_or(u32::MAX),
                });
            };
            if let Err(error) = self.materialize_task(context, &task) {
                self.materialize.push(task);
                return Err(error);
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: REDUCTIONS_PER_SLICE as u32,
        })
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
    fn host_parser_preserves_duplicate_object_members_in_source_order() {
        let mut stream =
            serde_json::Deserializer::from_slice(br#"{"a":1,"a":2}"#).into_iter::<HostJson>();
        let HostJson::Object(pairs) = stream.next().unwrap().unwrap() else {
            panic!("object input must remain an object")
        };
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0, b"a");
        assert_eq!(pairs[1].0, b"a");
        assert!(matches!(pairs[0].1, HostJson::Number(ref value) if value == "1"));
        assert!(matches!(pairs[1].1, HostJson::Number(ref value) if value == "2"));

        // These token-start positions are pinned by the jiffy 2.0.1 oracle.
        for (bytes, position) in [
            (b"tru".as_slice(), 1),
            (b"falze".as_slice(), 1),
            (b"nulx".as_slice(), 1),
            (b"[ tru ]".as_slice(), 3),
            (br#"{"a":[1,tru]}"#.as_slice(), 9),
        ] {
            let error = serde_json::Deserializer::from_slice(bytes)
                .into_iter::<HostJson>()
                .next()
                .unwrap()
                .unwrap_err();
            assert_eq!(
                DecodeContinuation::literal_fault_position(bytes, &error),
                Some(position)
            );
        }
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
}
