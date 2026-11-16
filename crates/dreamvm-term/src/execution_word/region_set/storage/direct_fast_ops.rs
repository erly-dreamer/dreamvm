//! Zero-allocation bounded fast paths over qualified `RegionSetCore` and
//! `ResidentLiteralArea` storage:
//! - `exact_map_lookup_in_owner`: direct `FlatMap` and `HamtMap` lookup for
//!   resident and unbound module-literal keys without creating `ColdSlot` area
//!   admissions (`no read creates an Area admission`),
//! - `try_phash2_direct_in_owner`: stack-only `erlang:phash2` (`make_hash2`)
//!   over bounded shallow terms without `Vec` frame allocation, and
//! - `try_alloc_reverse_list_in_owner`: single-pass contiguous `lists:reverse/2`
//!   into the vacant young tail.

#![forbid(unsafe_code)]

use super::*;
use crate::{
    PublicLiteralAreaRoot,
    execution_word::{
        FragmentBigIntSign,
        otp_internal_hash::{
            IHASH_C1, IHASH_C2, IHASH_TYPE_ARRAY_ELEMENT, IHASH_TYPE_BINARY, IHASH_TYPE_CAR,
            IHASH_TYPE_CDR, IHASH_TYPE_FLOAT, IHASH_TYPE_IMMEDIATE, IHASH_TYPE_LOCAL_REF,
            IHASH_TYPE_NEG_BIGNUM, IHASH_TYPE_POS_BIGNUM, IHASH_TYPE_STRING, IHASH_TYPE_TUPLE,
            OtpInternalHasher, otp_atom_word, otp_ihash_mix64, otp_local_pid_word, otp_nil_word,
            otp_small_word,
        },
    },
    otp_hamt::MapKeyHash64,
};

const MAX_FAST_MAP_KEY_STEPS: usize = 64;
const MAX_FAST_STACK: usize = 32;
const MAX_PHASH2_NODES: usize = 64;
const MAX_PHASH2_EVENTS: usize = 127;
const MAX_PHASH2_BINARY_BYTES: usize = 4096;

/// Key operand for [`RegionSetSegment::exact_map_lookup_bounded`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum DirectMapProbeKey<'a> {
    /// An already-resident `ExecutionWord` (immediate, `Direct`, or bound `External`).
    Resident(ExecutionWord),
    /// An unbound module literal root borrowed directly from its [`ResidentLiteralArea`]
    /// without admitting/binding the area into `RegionSetCore::cold`.
    UnboundLiteral {
        area: &'a ResidentLiteralArea,
        root: PublicLiteralAreaRoot,
    },
}

/// Outcome of [`RegionSetSegment::exact_map_lookup_bounded`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectMapLookupOutcome {
    /// Key is present (`Some(value_word)` when `want_value` was requested).
    Matched(Option<ExecutionWord>),
    /// Key is definitively absent from the map.
    Absent,
    /// Map/key shape or work budget requires the full semantic engine.
    Fallback,
}

#[derive(Clone, Copy)]
enum ProbeValueRef<'a> {
    Word(ExecutionWord),
    FragmentWord {
        area: &'a ResidentLiteralArea,
        word: FragmentStorageWord,
    },
    FragmentRoot {
        area: &'a ResidentLiteralArea,
        root: ResolvedFragmentRoot,
        words: &'a [FragmentStorageWord],
    },
}

#[derive(Clone, Copy)]
enum TupleFieldsRef<'a> {
    Direct(&'a [ObjectStorageWord]),
    Fragment {
        area: &'a ResidentLiteralArea,
        words: &'a [FragmentStorageWord],
    },
}

impl<'a> TupleFieldsRef<'a> {
    #[inline]
    fn len(self) -> usize {
        match self {
            Self::Direct(words) => words.len(),
            Self::Fragment { words, .. } => words.len(),
        }
    }

    #[inline]
    fn get(self, index: usize) -> Option<ProbeValueRef<'a>> {
        match self {
            Self::Direct(words) => Some(ProbeValueRef::Word(
                words.get(index)?.decode_execution().ok()?,
            )),
            Self::Fragment { area, words } => Some(ProbeValueRef::FragmentWord {
                area,
                word: *words.get(index)?,
            }),
        }
    }
}

#[derive(Clone, Copy)]
enum BigIntLimbsRef<'a> {
    Direct(&'a [ObjectStorageWord]),
    Fragment(&'a [FragmentStorageWord]),
}

impl<'a> BigIntLimbsRef<'a> {
    #[inline]
    fn len(self) -> usize {
        match self {
            Self::Direct(words) => words.len(),
            Self::Fragment(words) => words.len(),
        }
    }

    #[inline]
    fn get(self, index: usize) -> Option<u64> {
        match self {
            Self::Direct(words) => words.get(index).map(|w| w.raw()),
            Self::Fragment(words) => words.get(index).map(|w| w.scalar_payload_bits()),
        }
    }
}

#[derive(Clone, Copy)]
enum ClassifiedNode<'a> {
    Small(i64),
    Atom(u32),
    Nil,
    LocalPid {
        id: u32,
        serial: u32,
    },
    EmptyTuple,
    Float(u64),
    BigInt {
        negative: bool,
        limbs: BigIntLimbsRef<'a>,
    },
    LocalRef(LocalRefPayload),
    ByteBinary(&'a [u8]),
    InlineBinary {
        byte_len: usize,
        words: &'a [ObjectStorageWord],
    },
    Cons {
        head: ProbeValueRef<'a>,
        tail: ProbeValueRef<'a>,
    },
    Tuple(TupleFieldsRef<'a>),
}

impl<'a> ClassifiedNode<'a> {
    #[inline]
    fn otp_immediate_word(&self) -> Option<u64> {
        match *self {
            Self::Small(val) => Some(otp_small_word(val)),
            Self::Atom(idx) => {
                crate::atom_registry::resolve(idx)?;
                Some(otp_atom_word(idx))
            }
            Self::Nil => Some(otp_nil_word()),
            Self::LocalPid { id, serial } => Some(otp_local_pid_word(id, serial)),
            _ => None,
        }
    }
}

#[inline]
fn resolve_unbound_probe_key<'a>(key: DirectMapProbeKey<'a>) -> Option<ProbeValueRef<'a>> {
    match key {
        DirectMapProbeKey::Resident(word) => Some(ProbeValueRef::Word(word)),
        DirectMapProbeKey::UnboundLiteral { area, root } => {
            let temp_word = root.external_word(1)?;
            let DecodedExecutionWord::External(reference) = temp_word.decode().ok()? else {
                return None;
            };
            let (resolved, words) = area.resolve_public_external_root_and_words(reference)?;
            Some(ProbeValueRef::FragmentRoot {
                area,
                root: resolved,
                words,
            })
        }
    }
}

#[inline]
fn classify_fragment_object<'a>(
    area: &'a ResidentLiteralArea,
    root: ResolvedFragmentRoot,
    words: &'a [FragmentStorageWord],
) -> Option<ClassifiedNode<'a>> {
    match root.shape() {
        FragmentObjectShape::Cons => {
            if words.len() != 2 {
                return None;
            }
            Some(ClassifiedNode::Cons {
                head: ProbeValueRef::FragmentWord {
                    area,
                    word: words[0],
                },
                tail: ProbeValueRef::FragmentWord {
                    area,
                    word: words[1],
                },
            })
        }
        FragmentObjectShape::Tuple => {
            let fields = words.get(1..)?;
            if fields.is_empty() {
                Some(ClassifiedNode::EmptyTuple)
            } else {
                Some(ClassifiedNode::Tuple(TupleFieldsRef::Fragment {
                    area,
                    words: fields,
                }))
            }
        }
        FragmentObjectShape::Float => {
            if words.len() != 2 {
                return None;
            }
            let bits = words[1].scalar_payload_bits();
            if !f64::from_bits(bits).is_finite() {
                return None;
            }
            Some(ClassifiedNode::Float(bits))
        }
        FragmentObjectShape::BigInt => {
            if words.len() < 3 {
                return None;
            }
            let sign = match words[1].scalar_payload_bits() {
                raw if raw == FragmentBigIntSign::Positive as u64 => FragmentBigIntSign::Positive,
                raw if raw == FragmentBigIntSign::Negative as u64 => FragmentBigIntSign::Negative,
                _ => return None,
            };
            let limbs = words.get(2..)?;
            validate_canonical_bigint_bounds(
                sign,
                limbs.len(),
                limbs.first()?.scalar_payload_bits(),
                limbs.last()?.scalar_payload_bits(),
            )
            .ok()?;
            Some(ClassifiedNode::BigInt {
                negative: sign == FragmentBigIntSign::Negative,
                limbs: BigIntLimbsRef::Fragment(limbs),
            })
        }
        _ => None,
    }
}

#[inline]
fn classify_probe_ref<'a>(
    source: &'a LiveB5Source<'a>,
    value: ProbeValueRef<'a>,
) -> Option<ClassifiedNode<'a>> {
    match value {
        ProbeValueRef::Word(word) => match word.decode().ok()? {
            DecodedExecutionWord::Small(val) => Some(ClassifiedNode::Small(val)),
            DecodedExecutionWord::Atom(idx) => Some(ClassifiedNode::Atom(idx)),
            DecodedExecutionWord::Nil => Some(ClassifiedNode::Nil),
            DecodedExecutionWord::EmptyTuple => Some(ClassifiedNode::EmptyTuple),
            DecodedExecutionWord::LocalPid { id, serial } => {
                Some(ClassifiedNode::LocalPid { id, serial })
            }
            DecodedExecutionWord::NonValue => None,
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, kind) =
                    qualified_direct_coord(source.core, reference, RelocationWordLocation::Root(0))
                        .ok()?;
                let direct = source.core.direct(space);
                let live_words = owner_read::direct_live_words(source.core, space)?;
                if kind == DirectKind::Cons {
                    let end = start
                        .checked_add(2)
                        .filter(|&end| end <= live_words.len())?;
                    direct.validate_interior_range(space, start + 1, end).ok()?;
                    let head = live_words.get(start)?.decode_execution().ok()?;
                    let tail = live_words.get(start + 1)?.decode_execution().ok()?;
                    return Some(ClassifiedNode::Cons {
                        head: ProbeValueRef::Word(head),
                        tail: ProbeValueRef::Word(tail),
                    });
                }
                let ObjectStorageControl::Header(header) =
                    live_words.get(start)?.decode_control().ok()?
                else {
                    return None;
                };
                match header.kind() {
                    ObjectKind::Tuple => {
                        let end = usize::try_from(
                            header
                                .checked_end_word(start as u64, live_words.len() as u64)
                                .ok()?,
                        )
                        .ok()?;
                        direct.validate_interior_range(space, start + 1, end).ok()?;
                        let fields = live_words.get(start + 1..end)?;
                        if fields.is_empty() {
                            Some(ClassifiedNode::EmptyTuple)
                        } else {
                            Some(ClassifiedNode::Tuple(TupleFieldsRef::Direct(fields)))
                        }
                    }
                    ObjectKind::Float => {
                        let bits = source.direct_float_bits(space, start, header).ok()?;
                        Some(ClassifiedNode::Float(bits))
                    }
                    ObjectKind::BigInt => {
                        let view = source.direct_bigint_view(space, start, header).ok()?;
                        Some(ClassifiedNode::BigInt {
                            negative: view.is_negative(),
                            limbs: BigIntLimbsRef::Direct(view.limb_words),
                        })
                    }
                    ObjectKind::Ref => {
                        let payload = source.direct_ref_payload(space, start, header).ok()?;
                        Some(ClassifiedNode::LocalRef(payload))
                    }
                    ObjectKind::Binary => {
                        let (window, descriptor) = source
                            .validate_binary_window_with_lease(space, start, header)
                            .ok()?;
                        if !window.bit_len.is_multiple_of(8) {
                            return None;
                        }
                        let byte_len = usize::try_from(window.bit_len / 8).ok()?;
                        if let (Some(bit_start), Some(descriptor)) = (window.bit_start, descriptor)
                        {
                            if !bit_start.is_multiple_of(8) {
                                return None;
                            }
                            let byte_start = usize::try_from(bit_start / 8).ok()?;
                            let byte_end = byte_start.checked_add(byte_len)?;
                            let bytes = descriptor
                                .owner()
                                .accessible_bytes()
                                .get(byte_start..byte_end)?;
                            Some(ClassifiedNode::ByteBinary(bytes))
                        } else {
                            let data_words = usize::try_from(window.bit_len.div_ceil(64)).ok()?;
                            let end = start.checked_add(3)?.checked_add(data_words)?;
                            let words = direct.words.get(start + 3..end)?;
                            Some(ClassifiedNode::InlineBinary { byte_len, words })
                        }
                    }
                    _ => None,
                }
            }
            DecodedExecutionWord::External(reference) => {
                let (_, area) = source
                    .literal_area_binding(
                        reference,
                        RelocationWordLocation::Root(reference.word_offset() as usize),
                    )
                    .ok()?;
                let (root, words) = area.resolve_public_external_root_and_words(reference)?;
                classify_fragment_object(area, root, words)
            }
        },
        ProbeValueRef::FragmentWord { area, word } => match word.decode().ok()? {
            DecodedFragmentStorageWord::Small(val) => Some(ClassifiedNode::Small(val)),
            DecodedFragmentStorageWord::Atom(idx) => Some(ClassifiedNode::Atom(idx)),
            DecodedFragmentStorageWord::Nil => Some(ClassifiedNode::Nil),
            DecodedFragmentStorageWord::EmptyTuple => Some(ClassifiedNode::EmptyTuple),
            DecodedFragmentStorageWord::Local(reference) => {
                if reference.segment() != area.segment() {
                    return None;
                }
                let root = area.fragment_storage().resolve_reference(reference).ok()?;
                if area
                    .fragment_storage()
                    .is_private_map_allocation(root)
                    .ok()?
                {
                    return None;
                }
                let words = area.object_words(root)?;
                classify_fragment_object(area, root, words)
            }
            DecodedFragmentStorageWord::Header(_) => None,
        },
        ProbeValueRef::FragmentRoot { area, root, words } => {
            classify_fragment_object(area, root, words)
        }
    }
}

#[inline]
fn mix_byte_binary_ihash(hasher: &mut OtpInternalHasher, bytes: &[u8]) {
    let bit_len = (bytes.len() as u64) * 8;
    hasher.mix_alpha(IHASH_TYPE_BINARY);
    hasher.mix_beta(bit_len);
    if bytes.is_empty() {
        return;
    }
    let mut pos = 0_usize;
    while bytes.len() - pos >= 16 {
        let w0 = u64::from_le_bytes(bytes[pos..pos + 8].try_into().expect("8 bytes"));
        let w1 = u64::from_le_bytes(bytes[pos + 8..pos + 16].try_into().expect("8 bytes"));
        hasher.mix_alpha(w0);
        hasher.mix_beta(w1);
        pos += 16;
    }
    let rem = &bytes[pos..];
    if rem.len() >= 9 {
        let mut word = 0_u64;
        for (idx, &b) in rem.iter().enumerate().skip(8) {
            word ^= u64::from(b) << ((idx - 8) * 8);
        }
        word = word
            .wrapping_mul(IHASH_C2)
            .rotate_left(33)
            .wrapping_mul(IHASH_C1);
        hasher.beta ^= word;
    }
    if !rem.is_empty() {
        let mut word = 0_u64;
        for (idx, &b) in rem.iter().enumerate().take(rem.len().min(8)) {
            word ^= u64::from(b) << (idx * 8);
        }
        word = word
            .wrapping_mul(IHASH_C1)
            .rotate_left(31)
            .wrapping_mul(IHASH_C2);
        hasher.alpha ^= word;
    }
}

#[inline]
fn mix_inline_binary_ihash(
    hasher: &mut OtpInternalHasher,
    byte_len: usize,
    words: &[ObjectStorageWord],
) -> Option<()> {
    if byte_len > MAX_PHASH2_BINARY_BYTES {
        return None;
    }
    let bit_len = (byte_len as u64) * 8;
    hasher.mix_alpha(IHASH_TYPE_BINARY);
    hasher.mix_beta(bit_len);
    if byte_len == 0 {
        return Some(());
    }
    let mut word_idx = 0_usize;
    let mut rem_bytes = byte_len;
    while rem_bytes >= 16 {
        let b0 = words.get(word_idx)?.raw().to_be_bytes();
        let b1 = words.get(word_idx + 1)?.raw().to_be_bytes();
        hasher.mix_alpha(u64::from_le_bytes(b0));
        hasher.mix_beta(u64::from_le_bytes(b1));
        word_idx += 2;
        rem_bytes -= 16;
    }
    if rem_bytes > 0 {
        let mut tail = [0_u8; 16];
        let b0 = words.get(word_idx)?.raw().to_be_bytes();
        let copy0 = rem_bytes.min(8);
        tail[..copy0].copy_from_slice(&b0[..copy0]);
        if rem_bytes > 8 {
            let b1 = words.get(word_idx + 1)?.raw().to_be_bytes();
            let copy1 = rem_bytes - 8;
            tail[8..8 + copy1].copy_from_slice(&b1[..copy1]);
        }
        if rem_bytes >= 9 {
            let mut word = 0_u64;
            for (idx, &b) in tail.iter().enumerate().take(rem_bytes).skip(8) {
                word ^= u64::from(b) << ((idx - 8) * 8);
            }
            word = word
                .wrapping_mul(IHASH_C2)
                .rotate_left(33)
                .wrapping_mul(IHASH_C1);
            hasher.beta ^= word;
        }
        let mut word = 0_u64;
        for (idx, &b) in tail.iter().enumerate().take(rem_bytes.min(8)) {
            word ^= u64::from(b) << (idx * 8);
        }
        word = word
            .wrapping_mul(IHASH_C1)
            .rotate_left(31)
            .wrapping_mul(IHASH_C2);
        hasher.alpha ^= word;
    }
    Some(())
}

// Cache only the common shallow key shape within this immutable lookup. Each
// tuple is qualified once; candidate comparisons reuse the decoded probe.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SmallProbeScalar {
    Immediate(u64),
    EmptyTuple,
    Float(u64),
}

impl SmallProbeScalar {
    fn from_node(node: ClassifiedNode<'_>) -> Option<Self> {
        if let Some(word) = node.otp_immediate_word() {
            return Some(Self::Immediate(word));
        }
        match node {
            ClassifiedNode::EmptyTuple => Some(Self::EmptyTuple),
            ClassifiedNode::Float(bits) => Some(Self::Float(bits)),
            _ => None,
        }
    }

    #[inline]
    fn mix(self, hasher: &mut OtpInternalHasher) {
        match self {
            Self::Immediate(word) => hasher.mix_immediate(word),
            Self::EmptyTuple => {
                hasher.mix_alpha(IHASH_TYPE_TUPLE);
                hasher.mix_beta(0);
            }
            Self::Float(bits) => {
                hasher.mix_alpha(IHASH_TYPE_FLOAT);
                hasher.mix_beta(bits);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SmallProbeField {
    Scalar(SmallProbeScalar),
    Tuple {
        fields: [SmallProbeScalar; 4],
        len: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "bounded decoded tuple storage stays on the stack without heap allocation"
)]
enum SmallProbe {
    Scalar(SmallProbeScalar),
    Tuple {
        fields: [SmallProbeField; 4],
        len: usize,
    },
}

const UNUSED_SMALL_SCALAR: SmallProbeScalar = SmallProbeScalar::EmptyTuple;

impl SmallProbe {
    #[inline]
    fn read(source: &LiveB5Source<'_>, value: ProbeValueRef<'_>) -> Option<Self> {
        let node = classify_probe_ref(source, value)?;
        if let Some(scalar) = SmallProbeScalar::from_node(node) {
            return Some(Self::Scalar(scalar));
        }
        let ClassifiedNode::Tuple(tuple) = node else {
            return None;
        };
        let len = tuple.len();
        if len > 4 {
            return None;
        }
        let mut fields = [SmallProbeField::Scalar(UNUSED_SMALL_SCALAR); 4];
        for (index, field) in fields[..len].iter_mut().enumerate() {
            let node = classify_probe_ref(source, tuple.get(index)?)?;
            *field = if let Some(scalar) = SmallProbeScalar::from_node(node) {
                SmallProbeField::Scalar(scalar)
            } else {
                let ClassifiedNode::Tuple(tuple) = node else {
                    return None;
                };
                let len = tuple.len();
                if len > 4 {
                    return None;
                }
                let mut fields = [UNUSED_SMALL_SCALAR; 4];
                for (index, field) in fields[..len].iter_mut().enumerate() {
                    *field = SmallProbeScalar::from_node(classify_probe_ref(
                        source,
                        tuple.get(index)?,
                    )?)?;
                }
                SmallProbeField::Tuple { fields, len }
            };
        }
        Some(Self::Tuple { fields, len })
    }

    fn hash(self) -> u64 {
        if let Self::Scalar(SmallProbeScalar::Immediate(word)) = self {
            return otp_ihash_mix64(word);
        }
        let mut hasher = OtpInternalHasher::new(0);
        match self {
            Self::Scalar(scalar) => scalar.mix(&mut hasher),
            Self::Tuple { fields, len } => {
                hasher.mix_alpha(IHASH_TYPE_TUPLE);
                hasher.mix_beta(len as u64);
                mix_small_tuple_fields(&mut hasher, &fields[..len]);
            }
        }
        hasher.finish()
    }
}

// OTP mixes array-element markers in field order, but visits deferred compound
// fields after the remaining siblings, in reverse order. Recursion is bounded
// by the four fields of this already decoded small tuple.
fn mix_small_tuple_fields(hasher: &mut OtpInternalHasher, fields: &[SmallProbeField]) {
    let Some((first, rest)) = fields.split_first() else {
        return;
    };
    if let SmallProbeField::Scalar(SmallProbeScalar::Immediate(word)) = first {
        hasher.mix_immediate(*word);
        mix_small_tuple_fields(hasher, rest);
        return;
    }
    if !rest.is_empty() {
        hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
        mix_small_tuple_fields(hasher, rest);
    }
    match *first {
        SmallProbeField::Scalar(scalar) => scalar.mix(hasher),
        SmallProbeField::Tuple { fields, len } => {
            hasher.mix_alpha(IHASH_TYPE_TUPLE);
            hasher.mix_beta(len as u64);
            // All descendants here are scalar. Non-immediates are deferred in
            // the same order as compound tuple fields.
            let fields = fields.map(SmallProbeField::Scalar);
            mix_small_tuple_fields(hasher, &fields[..len]);
        }
    }
}

struct PreparedProbe<'a> {
    value: ProbeValueRef<'a>,
    small: Option<SmallProbe>,
}

impl<'a> PreparedProbe<'a> {
    fn new(source: &LiveB5Source<'_>, value: ProbeValueRef<'a>) -> Self {
        Self {
            value,
            small: SmallProbe::read(source, value),
        }
    }
}

/// Compute OTP's 64-bit internal map key hash directly over `RegionSetCore` /
/// `ResidentLiteralArea` storage without heap allocation or `ColdSlot` binding.
fn direct_otp_internal_hash_bounded<'a>(
    source: &'a LiveB5Source<'a>,
    probe: &PreparedProbe<'a>,
) -> Option<u64> {
    if let Some(small) = probe.small {
        return Some(small.hash());
    }
    let root_ref = probe.value;
    #[derive(Clone, Copy)]
    enum Task<'a> {
        Value(ProbeValueRef<'a>),
        TupleFields {
            fields: TupleFieldsRef<'a>,
            next: usize,
        },
        CdrMarker,
    }

    let root_node = classify_probe_ref(source, root_ref)?;
    if let Some(imm) = root_node.otp_immediate_word() {
        return Some(otp_ihash_mix64(imm));
    }

    let mut hasher = OtpInternalHasher::new(0);
    let mut stack = [Task::CdrMarker; MAX_FAST_STACK];
    stack[0] = Task::Value(root_ref);
    let mut sp = 1_usize;
    let mut steps = 0_usize;

    while sp > 0 {
        steps += 1;
        if steps > MAX_FAST_MAP_KEY_STEPS {
            return None;
        }
        sp -= 1;
        match stack[sp] {
            Task::CdrMarker => {
                hasher.mix_beta(IHASH_TYPE_CDR);
            }
            Task::TupleFields { fields, next } => {
                let count = fields.len();
                let elem = fields.get(next)?;
                if next + 1 == count {
                    if sp + 1 > MAX_FAST_STACK {
                        return None;
                    }
                    stack[sp] = Task::Value(elem);
                    sp += 1;
                } else {
                    let elem_node = classify_probe_ref(source, elem)?;
                    if let Some(imm) = elem_node.otp_immediate_word() {
                        hasher.mix_immediate(imm);
                        if sp + 1 > MAX_FAST_STACK {
                            return None;
                        }
                        stack[sp] = Task::TupleFields {
                            fields,
                            next: next + 1,
                        };
                        sp += 1;
                    } else {
                        if sp + 2 > MAX_FAST_STACK {
                            return None;
                        }
                        hasher.mix_alpha(IHASH_TYPE_ARRAY_ELEMENT);
                        stack[sp] = Task::Value(elem);
                        stack[sp + 1] = Task::TupleFields {
                            fields,
                            next: next + 1,
                        };
                        sp += 2;
                    }
                }
            }
            Task::Value(val_ref) => {
                let node = classify_probe_ref(source, val_ref)?;
                if let Some(imm) = node.otp_immediate_word() {
                    hasher.mix_immediate(imm);
                    continue;
                }
                match node {
                    ClassifiedNode::EmptyTuple => {
                        hasher.mix_alpha(IHASH_TYPE_TUPLE);
                        hasher.mix_beta(0);
                    }
                    ClassifiedNode::Float(bits) => {
                        hasher.mix_alpha(IHASH_TYPE_FLOAT);
                        hasher.mix_beta(bits);
                    }
                    ClassifiedNode::BigInt { negative, limbs } => {
                        let count = limbs.len();
                        steps = steps.saturating_add(count / 4);
                        if steps > MAX_FAST_MAP_KEY_STEPS {
                            return None;
                        }
                        let n = u32::try_from(count).ok()?;
                        let tag = if negative {
                            IHASH_TYPE_NEG_BIGNUM
                        } else {
                            IHASH_TYPE_POS_BIGNUM
                        };
                        hasher.mix_alpha_2f32(tag as u32, n);
                        let mut i = 0;
                        while i + 2 <= count {
                            hasher.mix_alpha(limbs.get(i)?);
                            hasher.mix_beta(limbs.get(i + 1)?);
                            i += 2;
                        }
                        if i < count {
                            hasher.mix_beta(limbs.get(i)?);
                        }
                    }
                    ClassifiedNode::LocalRef(payload) => {
                        let words = payload.ids();
                        hasher.mix_alpha_2f32(IHASH_TYPE_LOCAL_REF as u32, words[0]);
                        hasher.mix_beta_2f32(
                            words.get(1).copied().unwrap_or(0),
                            words.get(2).copied().unwrap_or(0),
                        );
                        if words.len() > 3 {
                            hasher.mix_alpha_2f32(words[3], words.get(4).copied().unwrap_or(0));
                        }
                    }
                    ClassifiedNode::ByteBinary(bytes) => {
                        if bytes.len() > MAX_PHASH2_BINARY_BYTES {
                            return None;
                        }
                        steps = steps.saturating_add(bytes.len() / 64);
                        if steps > MAX_FAST_MAP_KEY_STEPS {
                            return None;
                        }
                        mix_byte_binary_ihash(&mut hasher, bytes);
                    }
                    ClassifiedNode::InlineBinary { byte_len, words } => {
                        steps = steps.saturating_add(byte_len / 64);
                        if steps > MAX_FAST_MAP_KEY_STEPS {
                            return None;
                        }
                        mix_inline_binary_ihash(&mut hasher, byte_len, words)?;
                    }
                    ClassifiedNode::Tuple(fields) => {
                        let arity = fields.len();
                        hasher.mix_alpha(IHASH_TYPE_TUPLE);
                        hasher.mix_beta(arity as u64);
                        if arity > 0 {
                            if sp + 1 > MAX_FAST_STACK {
                                return None;
                            }
                            stack[sp] = Task::TupleFields { fields, next: 0 };
                            sp += 1;
                        }
                    }
                    ClassifiedNode::Cons { head, tail } => {
                        let head_node = classify_probe_ref(source, head)?;
                        if let ClassifiedNode::Small(v) = head_node
                            && let Ok(first_byte) = u8::try_from(v)
                        {
                            let mut packed = u32::from(first_byte);
                            let mut packed_len = 1_u8;
                            let mut cur_tail = tail;
                            loop {
                                steps += 1;
                                if steps > MAX_FAST_MAP_KEY_STEPS {
                                    return None;
                                }
                                let tail_node = classify_probe_ref(source, cur_tail)?;
                                if let ClassifiedNode::Cons {
                                    head: next_head,
                                    tail: next_tail,
                                } = tail_node
                                    && let ClassifiedNode::Small(nv) =
                                        classify_probe_ref(source, next_head)?
                                    && let Ok(next_byte) = u8::try_from(nv)
                                {
                                    packed = (packed << 8) | u32::from(next_byte);
                                    packed_len += 1;
                                    if packed_len == 4 {
                                        hasher.mix_alpha_2f32(
                                            (IHASH_TYPE_STRING | (4 << 8)) as u32,
                                            packed,
                                        );
                                        packed = 0;
                                        packed_len = 0;
                                    }
                                    cur_tail = next_tail;
                                } else {
                                    break;
                                }
                            }
                            if packed_len != 0 {
                                hasher.mix_alpha_2f32(
                                    (IHASH_TYPE_STRING | ((u64::from(packed_len)) << 8)) as u32,
                                    packed,
                                );
                            }
                            if sp + 1 > MAX_FAST_STACK {
                                return None;
                            }
                            stack[sp] = Task::Value(cur_tail);
                            sp += 1;
                        } else if let Some(imm) = head_node.otp_immediate_word() {
                            let tail_is_cons = matches!(
                                classify_probe_ref(source, tail)?,
                                ClassifiedNode::Cons { .. }
                            );
                            hasher
                                .mix_alpha_2f32(IHASH_TYPE_IMMEDIATE as u32, IHASH_TYPE_CAR as u32);
                            hasher.mix_beta(imm);
                            if !tail_is_cons {
                                hasher.mix_alpha(IHASH_TYPE_CDR);
                            }
                            if sp + 1 > MAX_FAST_STACK {
                                return None;
                            }
                            stack[sp] = Task::Value(tail);
                            sp += 1;
                        } else {
                            let tail_is_cons = matches!(
                                classify_probe_ref(source, tail)?,
                                ClassifiedNode::Cons { .. }
                            );
                            let needed = 2 + usize::from(!tail_is_cons);
                            if sp + needed > MAX_FAST_STACK {
                                return None;
                            }
                            stack[sp] = Task::Value(tail);
                            sp += 1;
                            if !tail_is_cons {
                                stack[sp] = Task::CdrMarker;
                                sp += 1;
                            }
                            hasher.mix_alpha(IHASH_TYPE_CAR);
                            stack[sp] = Task::Value(head);
                            sp += 1;
                        }
                    }
                    ClassifiedNode::Small(_)
                    | ClassifiedNode::Atom(_)
                    | ClassifiedNode::Nil
                    | ClassifiedNode::LocalPid { .. } => {
                        unreachable!("handled by immediate fast path")
                    }
                }
            }
        }
    }
    Some(hasher.finish())
}

#[inline]
fn inline_words_eq_bytes(byte_len: usize, words: &[ObjectStorageWord], bytes: &[u8]) -> bool {
    if byte_len != bytes.len() {
        return false;
    }
    for (idx, chunk) in bytes.chunks(8).enumerate() {
        let Some(word) = words.get(idx) else {
            return false;
        };
        let be = word.raw().to_be_bytes();
        if be[..chunk.len()] != *chunk {
            return false;
        }
    }
    true
}

/// Exact (`=:=`) bounded structural equality between a resident `ExecutionWord`
/// and a `ProbeValueRef` (`Resident` or `UnboundLiteral`).
fn direct_exact_equal_bounded<'a>(
    source: &'a LiveB5Source<'a>,
    left_word: ExecutionWord,
    probe: &PreparedProbe<'a>,
) -> Option<bool> {
    if let Some(right) = probe.small
        && let Some(left) = SmallProbe::read(source, ProbeValueRef::Word(left_word))
    {
        return Some(left == right);
    }
    let right_root = probe.value;
    #[derive(Clone, Copy)]
    enum EqTask<'a> {
        Pair(ProbeValueRef<'a>, ProbeValueRef<'a>),
        TupleSlice {
            left: TupleFieldsRef<'a>,
            right: TupleFieldsRef<'a>,
            next: usize,
        },
    }

    if let ProbeValueRef::Word(rw) = right_root
        && left_word == rw
        && let Ok(Some(true)) = exact_equality::compare_same_source_immediates(left_word, rw)
    {
        return Some(true);
    }

    let mut stack = [EqTask::Pair(ProbeValueRef::Word(left_word), right_root); MAX_FAST_STACK];
    let mut sp = 1_usize;
    let mut steps = 0_usize;

    while sp > 0 {
        steps += 1;
        if steps > MAX_FAST_MAP_KEY_STEPS {
            return None;
        }
        sp -= 1;
        let (lhs, rhs) = match stack[sp] {
            EqTask::Pair(l, r) => (l, r),
            EqTask::TupleSlice { left, right, next } => {
                let len = left.len();
                let l = left.get(next)?;
                let r = right.get(next)?;
                if next + 1 < len {
                    stack[sp] = EqTask::TupleSlice {
                        left,
                        right,
                        next: next + 1,
                    };
                    sp += 1;
                }
                (l, r)
            }
        };

        if let (ProbeValueRef::Word(lw), ProbeValueRef::Word(rw)) = (lhs, rhs)
            && lw == rw
            && matches!(
                lw.decode().ok()?,
                DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::Nil
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::LocalPid { .. }
            )
        {
            if let DecodedExecutionWord::Atom(idx) = lw.decode().ok()? {
                crate::atom_registry::resolve(idx)?;
            }
            continue;
        }

        let ln = classify_probe_ref(source, lhs)?;
        let rn = classify_probe_ref(source, rhs)?;
        match (ln, rn) {
            (ClassifiedNode::Small(a), ClassifiedNode::Small(b)) => {
                if a != b {
                    return Some(false);
                }
            }
            (ClassifiedNode::Atom(a), ClassifiedNode::Atom(b)) => {
                crate::atom_registry::resolve(a)?;
                crate::atom_registry::resolve(b)?;
                if a != b {
                    return Some(false);
                }
            }
            (ClassifiedNode::Nil, ClassifiedNode::Nil)
            | (ClassifiedNode::EmptyTuple, ClassifiedNode::EmptyTuple) => {}
            (
                ClassifiedNode::LocalPid {
                    id: a_id,
                    serial: a_s,
                },
                ClassifiedNode::LocalPid {
                    id: b_id,
                    serial: b_s,
                },
            ) => {
                if a_id != b_id || a_s != b_s {
                    return Some(false);
                }
            }
            (ClassifiedNode::Float(a), ClassifiedNode::Float(b)) => {
                // OTP 27+ exact equality (`=:=`) distinguishes +0.0 and -0.0 by raw IEEE bits.
                if a != b {
                    return Some(false);
                }
            }
            (
                ClassifiedNode::BigInt {
                    negative: an,
                    limbs: al,
                },
                ClassifiedNode::BigInt {
                    negative: bn,
                    limbs: bl,
                },
            ) => {
                if an != bn || al.len() != bl.len() {
                    return Some(false);
                }
                for i in 0..al.len() {
                    if al.get(i)? != bl.get(i)? {
                        return Some(false);
                    }
                }
            }
            (ClassifiedNode::LocalRef(a), ClassifiedNode::LocalRef(b)) => {
                if crate::execution_word::persistent_map_store::compare_reference_words(
                    a.ids(),
                    b.ids(),
                ) != core::cmp::Ordering::Equal
                {
                    return Some(false);
                }
            }
            (ClassifiedNode::ByteBinary(a), ClassifiedNode::ByteBinary(b)) => {
                steps = steps.saturating_add(a.len() / 64);
                if steps > MAX_FAST_MAP_KEY_STEPS {
                    return None;
                }
                if a != b {
                    return Some(false);
                }
            }
            (
                ClassifiedNode::InlineBinary {
                    byte_len: al,
                    words: aw,
                },
                ClassifiedNode::InlineBinary {
                    byte_len: bl,
                    words: bw,
                },
            ) => {
                steps = steps.saturating_add(al / 64);
                if steps > MAX_FAST_MAP_KEY_STEPS {
                    return None;
                }
                if al != bl || aw.iter().map(|w| w.raw()).ne(bw.iter().map(|w| w.raw())) {
                    return Some(false);
                }
            }
            (
                ClassifiedNode::InlineBinary { byte_len, words },
                ClassifiedNode::ByteBinary(bytes),
            )
            | (
                ClassifiedNode::ByteBinary(bytes),
                ClassifiedNode::InlineBinary { byte_len, words },
            ) => {
                steps = steps.saturating_add(byte_len / 64);
                if steps > MAX_FAST_MAP_KEY_STEPS {
                    return None;
                }
                if !inline_words_eq_bytes(byte_len, words, bytes) {
                    return Some(false);
                }
            }
            (
                ClassifiedNode::Cons { head: lh, tail: lt },
                ClassifiedNode::Cons { head: rh, tail: rt },
            ) => {
                if sp + 2 > MAX_FAST_STACK {
                    return None;
                }
                stack[sp] = EqTask::Pair(lt, rt);
                stack[sp + 1] = EqTask::Pair(lh, rh);
                sp += 2;
            }
            (ClassifiedNode::Tuple(lf), ClassifiedNode::Tuple(rf)) => {
                if lf.len() != rf.len() {
                    return Some(false);
                }
                if lf.len() > 0 {
                    if sp + 1 > MAX_FAST_STACK {
                        return None;
                    }
                    stack[sp] = EqTask::TupleSlice {
                        left: lf,
                        right: rf,
                        next: 0,
                    };
                    sp += 1;
                }
            }
            _ => return Some(false),
        }
    }
    Some(true)
}

#[inline]
fn qualify_returned_value(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
    want_value: bool,
) -> Option<DirectMapLookupOutcome> {
    if !want_value {
        return Some(DirectMapLookupOutcome::Matched(None));
    }
    let decoded = word.decode().ok()?;
    owner
        .validate_decoded_owner_term_in_source(decoded, Some(source))
        .ok()?;
    Some(DirectMapLookupOutcome::Matched(Some(word)))
}

pub(super) fn exact_map_lookup_in_owner(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    map_word: ExecutionWord,
    key: DirectMapProbeKey<'_>,
    want_value: bool,
) -> DirectMapLookupOutcome {
    if let DirectMapProbeKey::Resident(probe_word) = key
        && segment::qualify_word_in_core(owner, core, probe_word).is_err()
    {
        return DirectMapLookupOutcome::Fallback;
    }
    let Some(probe_ref) = resolve_unbound_probe_key(key) else {
        return DirectMapLookupOutcome::Fallback;
    };
    let source = LiveB5Source::from_qualified_core(core);

    match map_word.decode() {
        Ok(DecodedExecutionWord::Direct(reference)) if reference.kind() == DirectKind::Boxed => {
            let Ok((space, start, DirectKind::Boxed)) =
                source.direct_coordinate(reference, RelocationWordLocation::Root(0))
            else {
                return DirectMapLookupOutcome::Fallback;
            };
            let Ok(Some(view)) = DirectMapAllocationView::at(&source, space, start) else {
                return DirectMapLookupOutcome::Fallback;
            };
            if view.is_private() {
                return DirectMapLookupOutcome::Fallback;
            }
            match view.kind() {
                DirectMapAllocationKind::FlatMap { pair_count } => {
                    if pair_count == 0 {
                        return DirectMapLookupOutcome::Absent;
                    }
                    if pair_count > 32 {
                        return DirectMapLookupOutcome::Fallback;
                    }
                    let Some(live_words) = owner_read::direct_live_words(core, space) else {
                        return DirectMapLookupOutcome::Fallback;
                    };
                    let Ok(keys_tuple) = live_words
                        .get(start + 2)
                        .ok_or(())
                        .and_then(|w| w.decode_execution().map_err(|_| ()))
                    else {
                        return DirectMapLookupOutcome::Fallback;
                    };
                    let Some(ClassifiedNode::Tuple(keys_fields)) =
                        classify_probe_ref(&source, ProbeValueRef::Word(keys_tuple))
                    else {
                        return DirectMapLookupOutcome::Fallback;
                    };
                    if keys_fields.len() != pair_count {
                        return DirectMapLookupOutcome::Fallback;
                    }
                    let probe = PreparedProbe::new(&source, probe_ref);
                    for i in 0..pair_count {
                        let Some(ProbeValueRef::Word(cand_key)) = keys_fields.get(i) else {
                            let Some(cand_ref) = keys_fields.get(i) else {
                                return DirectMapLookupOutcome::Fallback;
                            };
                            // Keys tuple is a bound LiteralArea tuple: mint its owner word via view.
                            let ProbeValueRef::FragmentWord { area, word } = cand_ref else {
                                return DirectMapLookupOutcome::Fallback;
                            };
                            let DecodedExecutionWord::External(keys_ext) = keys_tuple
                                .decode()
                                .unwrap_or(DecodedExecutionWord::NonValue)
                            else {
                                return DirectMapLookupOutcome::Fallback;
                            };
                            let Some(cand_word) =
                                fragment_word_to_bound_execution(area, keys_ext.owner_slot(), word)
                            else {
                                return DirectMapLookupOutcome::Fallback;
                            };
                            match direct_exact_equal_bounded(&source, cand_word, &probe) {
                                Some(true) => {
                                    let Some(val_word) = live_words
                                        .get(start + 3 + i)
                                        .and_then(|w| w.decode_execution().ok())
                                    else {
                                        return DirectMapLookupOutcome::Fallback;
                                    };
                                    return qualify_returned_value(
                                        owner, &source, val_word, want_value,
                                    )
                                    .unwrap_or(DirectMapLookupOutcome::Fallback);
                                }
                                Some(false) => continue,
                                None => return DirectMapLookupOutcome::Fallback,
                            }
                        };
                        match direct_exact_equal_bounded(&source, cand_key, &probe) {
                            Some(true) => {
                                let Some(val_word) = live_words
                                    .get(start + 3 + i)
                                    .and_then(|w| w.decode_execution().ok())
                                else {
                                    return DirectMapLookupOutcome::Fallback;
                                };
                                return qualify_returned_value(
                                    owner, &source, val_word, want_value,
                                )
                                .unwrap_or(DirectMapLookupOutcome::Fallback);
                            }
                            Some(false) => {}
                            None => return DirectMapLookupOutcome::Fallback,
                        }
                    }
                    DirectMapLookupOutcome::Absent
                }
                DirectMapAllocationKind::HamtHead { .. } => {
                    let probe = PreparedProbe::new(&source, probe_ref);
                    let Some(hash) = direct_otp_internal_hash_bounded(&source, &probe) else {
                        return DirectMapLookupOutcome::Fallback;
                    };
                    let root = DirectHamtNodeRef::Process {
                        space,
                        start,
                        kind: view.kind(),
                    };
                    let Ok(route) = direct_hamt_point_route_from_node(
                        &source,
                        root,
                        MapKeyHash64::from_raw(hash),
                    ) else {
                        return DirectMapLookupOutcome::Fallback;
                    };
                    for idx in 0..route.candidate_count() {
                        let Ok(cand_key) = route.candidate_key(&source, idx) else {
                            return DirectMapLookupOutcome::Fallback;
                        };
                        match direct_exact_equal_bounded(&source, cand_key, &probe) {
                            Some(true) => {
                                if !want_value {
                                    return DirectMapLookupOutcome::Matched(None);
                                }
                                let Ok(val_word) = route.candidate_value(&source, idx) else {
                                    return DirectMapLookupOutcome::Fallback;
                                };
                                return qualify_returned_value(owner, &source, val_word, true)
                                    .unwrap_or(DirectMapLookupOutcome::Fallback);
                            }
                            Some(false) => {}
                            None => return DirectMapLookupOutcome::Fallback,
                        }
                    }
                    DirectMapLookupOutcome::Absent
                }
                _ => DirectMapLookupOutcome::Fallback,
            }
        }
        Ok(DecodedExecutionWord::External(reference))
            if reference.kind() == ExternalKind::Boxed =>
        {
            let Ok(Some(kind @ DirectMapAllocationKind::FlatMap { pair_count })) =
                LiteralAreaMapAllocationView::public_value_kind(
                    &source,
                    reference,
                    RelocationWordLocation::Root(0),
                )
            else {
                return DirectMapLookupOutcome::Fallback;
            };
            if pair_count == 0 {
                return DirectMapLookupOutcome::Absent;
            }
            if pair_count > 32 {
                return DirectMapLookupOutcome::Fallback;
            }
            let Ok(view) = LiteralAreaMapAllocationView::at(
                &source,
                reference,
                kind,
                RelocationWordLocation::Root(0),
            ) else {
                return DirectMapLookupOutcome::Fallback;
            };
            let Ok(Some(LiteralAreaMapAllocationField::PublicValue { value: keys_tuple })) =
                view.field_at(2, RelocationWordLocation::Root(0))
            else {
                return DirectMapLookupOutcome::Fallback;
            };
            let Ok(DecodedExecutionWord::External(keys_ref)) = keys_tuple.decode() else {
                return DirectMapLookupOutcome::Fallback;
            };
            let Ok(keys_view) =
                LiteralAreaObjectView::at(&source, keys_ref, RelocationWordLocation::Root(0))
            else {
                return DirectMapLookupOutcome::Fallback;
            };
            if keys_view.shape() != FragmentObjectShape::Tuple
                || keys_view.physical_words() != pair_count + 1
            {
                return DirectMapLookupOutcome::Fallback;
            }
            let probe = PreparedProbe::new(&source, probe_ref);
            for i in 0..pair_count {
                let Ok(Some(cand_key)) =
                    keys_view.public_value_at(i + 1, RelocationWordLocation::Root(0))
                else {
                    return DirectMapLookupOutcome::Fallback;
                };
                match direct_exact_equal_bounded(&source, cand_key, &probe) {
                    Some(true) => {
                        if !want_value {
                            return DirectMapLookupOutcome::Matched(None);
                        }
                        let Ok(Some(LiteralAreaMapAllocationField::PublicValue { value })) =
                            view.field_at(3 + i, RelocationWordLocation::Root(0))
                        else {
                            return DirectMapLookupOutcome::Fallback;
                        };
                        return qualify_returned_value(owner, &source, value, true)
                            .unwrap_or(DirectMapLookupOutcome::Fallback);
                    }
                    Some(false) => {}
                    None => return DirectMapLookupOutcome::Fallback,
                }
            }
            DirectMapLookupOutcome::Absent
        }
        _ => DirectMapLookupOutcome::Fallback,
    }
}

#[inline]
fn fragment_word_to_bound_execution(
    area: &ResidentLiteralArea,
    binding_slot: u32,
    word: FragmentStorageWord,
) -> Option<ExecutionWord> {
    match word.decode().ok()? {
        DecodedFragmentStorageWord::Small(v) => ExecutionWord::small(v).ok(),
        DecodedFragmentStorageWord::Atom(idx) => ExecutionWord::atom(idx).ok(),
        DecodedFragmentStorageWord::Nil => Some(ExecutionWord::nil()),
        DecodedFragmentStorageWord::EmptyTuple => Some(ExecutionWord::empty_tuple()),
        DecodedFragmentStorageWord::Local(reference) => {
            if reference.segment() != area.segment() {
                return None;
            }
            let root = area.fragment_storage().resolve_reference(reference).ok()?;
            area.external_word_for_root(binding_slot, root)
        }
        DecodedFragmentStorageWord::Header(_) => None,
    }
}

// ============================================================================
// Stack-only `make_hash2` (`erlang:phash2`) over qualified `RegionSetCore`
// ============================================================================

const H2_CONST: u32 = 0x9e37_79b9;
const H2_CONST_2: u32 = 0x3c6e_f372;
const H2_CONST_3: u32 = 0xdaa6_6d2b;
const H2_CONST_4: u32 = 0x78dd_e6e4;
const H2_CONST_5: u32 = 0x1715_609d;
const H2_CONST_7: u32 = 0x5384_540f;
const H2_CONST_9: u32 = 0x8ff3_4781;
const H2_CONST_10: u32 = 0x2e2a_c13a;
const H2_CONST_11: u32 = 0xcc62_3af3;
const H2_CONST_12: u32 = 0x6a99_b4ac;
const H2_CONST_13: u32 = 0x08d1_2e65;
const H2_NIL_SEED: u32 = 3_468_870_702;
const H2_NIL_DEF: u32 = 0x02;

#[inline]
#[allow(clippy::many_single_char_names)]
fn h2_mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(b).wrapping_sub(c) ^ (c >> 13);
    b = b.wrapping_sub(c).wrapping_sub(a) ^ (a << 8);
    c = c.wrapping_sub(a).wrapping_sub(b) ^ (b >> 13);
    a = a.wrapping_sub(b).wrapping_sub(c) ^ (c >> 12);
    b = b.wrapping_sub(c).wrapping_sub(a) ^ (a << 16);
    c = c.wrapping_sub(a).wrapping_sub(b) ^ (b >> 5);
    a = a.wrapping_sub(b).wrapping_sub(c) ^ (c >> 3);
    b = b.wrapping_sub(c).wrapping_sub(a) ^ (a << 10);
    c = c.wrapping_sub(a).wrapping_sub(b) ^ (b >> 15);
    (a, b, c)
}

#[inline]
fn h2_uint32_2(hash: u32, e1: u32, e2: u32, aconst: u32) -> u32 {
    h2_mix(aconst.wrapping_add(e1), aconst.wrapping_add(e2), hash).2
}

#[inline]
fn h2_uint32(hash: u32, val: u32, aconst: u32) -> u32 {
    h2_uint32_2(hash, val, 0, aconst)
}

#[inline]
fn h2_small(mut hash: u32, value: i64) -> u32 {
    if ((value >> 27).wrapping_add(1) as u64) < 2 {
        let v = value as i32;
        if v < 0 {
            hash = h2_uint32(hash, i64::from(v).unsigned_abs() as u32, H2_CONST);
        }
        h2_uint32(hash, v as u32, H2_CONST)
    } else {
        let (constant, mag) = if value < 0 {
            (H2_CONST_10, value.unsigned_abs())
        } else {
            (H2_CONST_11, value as u64)
        };
        h2_uint32_2(hash, mag as u32, (mag >> 32) as u32, constant)
    }
}

#[inline]
fn h2_atom_name(name: &[u8]) -> u32 {
    let mut hash = 0_u32;
    let mut i = 0;
    while i < name.len() {
        let mut v = u32::from(name[i]);
        if i + 1 < name.len() && (v & 0xfe) == 0xc2 && (name[i + 1] & 0xc0) == 0x80 {
            v = ((v << 6) | (u32::from(name[i + 1]) & 0x3f)) & 0xff;
            i += 2;
        } else {
            i += 1;
        }
        hash = (hash << 4).wrapping_add(v);
        let high = hash & 0xf000_0000;
        if high != 0 {
            hash ^= high >> 24;
            hash ^= high;
        }
    }
    hash
}

fn h2_block(block: &[u8], initval: u32) -> u32 {
    let mut a = H2_CONST;
    let mut b = H2_CONST;
    let mut c = initval;
    let loop_end = block.len() - (block.len() % 12);
    let mut idx = 0;
    while idx < loop_end {
        a = a.wrapping_add(u32::from_le_bytes([
            block[idx],
            block[idx + 1],
            block[idx + 2],
            block[idx + 3],
        ]));
        b = b.wrapping_add(u32::from_le_bytes([
            block[idx + 4],
            block[idx + 5],
            block[idx + 6],
            block[idx + 7],
        ]));
        c = c.wrapping_add(u32::from_le_bytes([
            block[idx + 8],
            block[idx + 9],
            block[idx + 10],
            block[idx + 11],
        ]));
        (a, b, c) = h2_mix(a, b, c);
        idx += 12;
    }
    let tail = &block[loop_end..];
    c = c.wrapping_add(block.len() as u32);
    if tail.len() >= 11 {
        c = c.wrapping_add(u32::from(tail[10]) << 24);
    }
    if tail.len() >= 10 {
        c = c.wrapping_add(u32::from(tail[9]) << 16);
    }
    if tail.len() >= 9 {
        c = c.wrapping_add(u32::from(tail[8]) << 8);
    }
    if tail.len() >= 8 {
        b = b.wrapping_add(u32::from(tail[7]) << 24);
    }
    if tail.len() >= 7 {
        b = b.wrapping_add(u32::from(tail[6]) << 16);
    }
    if tail.len() >= 6 {
        b = b.wrapping_add(u32::from(tail[5]) << 8);
    }
    if tail.len() >= 5 {
        b = b.wrapping_add(u32::from(tail[4]));
    }
    if tail.len() >= 4 {
        a = a.wrapping_add(u32::from(tail[3]) << 24);
    }
    if tail.len() >= 3 {
        a = a.wrapping_add(u32::from(tail[2]) << 16);
    }
    if tail.len() >= 2 {
        a = a.wrapping_add(u32::from(tail[1]) << 8);
    }
    if !tail.is_empty() {
        a = a.wrapping_add(u32::from(tail[0]));
    }
    h2_mix(a, b, c).2
}

/// Fast zero-allocation `make_hash2` (`erlang:phash2`) for bounded terms
/// (`< 128` portable-hash events, so `0` extra reductions apply).
pub(super) fn try_phash2_direct_in_core(core: &RegionSetCore, word: ExecutionWord) -> Option<u32> {
    #[derive(Clone, Copy)]
    enum H2Task<'a> {
        Value(ProbeValueRef<'a>),
        TupleFields {
            fields: TupleFieldsRef<'a>,
            next: usize,
        },
    }

    match word.decode().ok()? {
        DecodedExecutionWord::Small(val) => return Some(h2_small(0, val)),
        DecodedExecutionWord::Nil => return Some(H2_NIL_SEED),
        DecodedExecutionWord::Atom(idx) => {
            let atom = crate::atom_registry::resolve(idx)?;
            return Some(h2_atom_name(atom.name().as_bytes()));
        }
        DecodedExecutionWord::EmptyTuple => return Some(h2_uint32(0, 0, H2_CONST_9)),
        DecodedExecutionWord::LocalPid { id, .. } => return Some(h2_uint32(0, id, H2_CONST_5)),
        DecodedExecutionWord::NonValue => return None,
        _ => {}
    }

    let source = LiveB5Source::from_qualified_core(core);
    let mut hash = 0_u32;
    let mut events = 0_usize;
    let mut nodes = 0_usize;
    let mut bin_bytes_left = MAX_PHASH2_BINARY_BYTES;
    let mut stack = [H2Task::Value(ProbeValueRef::Word(word)); MAX_FAST_STACK];
    let mut sp = 1_usize;

    while sp > 0 {
        sp -= 1;
        let val_ref = match stack[sp] {
            H2Task::Value(v) => v,
            H2Task::TupleFields { fields, next } => {
                let len = fields.len();
                let elem = fields.get(next)?;
                if next + 1 < len {
                    stack[sp] = H2Task::TupleFields {
                        fields,
                        next: next + 1,
                    };
                    sp += 1;
                }
                elem
            }
        };

        nodes += 1;
        if nodes > MAX_PHASH2_NODES {
            return None;
        }
        match classify_probe_ref(&source, val_ref)? {
            ClassifiedNode::Small(v) => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = h2_small(hash, v);
            }
            ClassifiedNode::Nil => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = if hash == 0 {
                    H2_NIL_SEED
                } else {
                    h2_uint32(hash, H2_NIL_DEF, H2_CONST_2)
                };
            }
            ClassifiedNode::Atom(idx) => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                let atom = crate::atom_registry::resolve(idx)?;
                let v = h2_atom_name(atom.name().as_bytes());
                hash = if hash == 0 {
                    v
                } else {
                    h2_uint32(hash, v, H2_CONST_3)
                };
            }
            ClassifiedNode::LocalPid { id, .. } => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = h2_uint32(hash, id, H2_CONST_5);
            }
            ClassifiedNode::LocalRef(payload) => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = h2_uint32(hash, payload.ids()[0], H2_CONST_7);
            }
            ClassifiedNode::EmptyTuple => {
                events += 2;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = h2_uint32(hash, 0, H2_CONST_9);
            }
            ClassifiedNode::Float(bits) => {
                events += 1;
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                let f = f64::from_bits(bits);
                let norm = if f == 0.0 { 0.0_f64.to_bits() } else { bits };
                hash = h2_uint32_2(hash, (norm >> 32) as u32, norm as u32, H2_CONST_12);
            }
            ClassifiedNode::Tuple(fields) => {
                let arity = fields.len();
                events = events.saturating_add(2);
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                hash = h2_uint32(hash, arity as u32, H2_CONST_9);
                if arity > 0 {
                    if sp + 1 > MAX_FAST_STACK {
                        return None;
                    }
                    stack[sp] = H2Task::TupleFields { fields, next: 0 };
                    sp += 1;
                }
            }
            ClassifiedNode::ByteBinary(bytes) => {
                bin_bytes_left = bin_bytes_left.checked_sub(bytes.len())?;
                events = events.saturating_add(2 + bytes.len().div_ceil(8));
                if events > MAX_PHASH2_EVENTS {
                    return None;
                }
                let c = H2_CONST_13.wrapping_add(hash);
                hash = if bytes.is_empty() {
                    c
                } else {
                    h2_block(bytes, c)
                };
            }
            ClassifiedNode::Cons { mut head, mut tail } => {
                let mut packed = 0_u32;
                let mut packed_len = 0_u8;
                loop {
                    events = events.saturating_add(2);
                    if events > MAX_PHASH2_EVENTS {
                        return None;
                    }
                    let head_node = classify_probe_ref(&source, head)?;
                    // Defer BigInt list heads to the full PortableHashStream.
                    if matches!(head_node, ClassifiedNode::BigInt { .. }) {
                        return None;
                    }
                    if let ClassifiedNode::Small(v) = head_node
                        && let Ok(byte) = u8::try_from(v)
                    {
                        packed = (packed << 8).wrapping_add(u32::from(byte));
                        if packed_len == 3 {
                            hash = h2_uint32(hash, packed, H2_CONST_4);
                            packed = 0;
                            packed_len = 0;
                        } else {
                            packed_len += 1;
                        }
                        if let ClassifiedNode::Cons {
                            head: next_head,
                            tail: next_tail,
                        } = classify_probe_ref(&source, tail)?
                        {
                            nodes += 1;
                            if nodes > MAX_PHASH2_NODES {
                                return None;
                            }
                            head = next_head;
                            tail = next_tail;
                            continue;
                        }
                        if packed_len > 0 {
                            hash = h2_uint32(hash, packed, H2_CONST_4);
                        }
                        if sp + 1 > MAX_FAST_STACK {
                            return None;
                        }
                        stack[sp] = H2Task::Value(tail);
                        sp += 1;
                        break;
                    }
                    if packed_len > 0 {
                        hash = h2_uint32(hash, packed, H2_CONST_4);
                    }
                    if sp + 2 > MAX_FAST_STACK {
                        return None;
                    }
                    stack[sp] = H2Task::Value(tail);
                    stack[sp + 1] = H2Task::Value(head);
                    sp += 2;
                    break;
                }
            }
            ClassifiedNode::BigInt { .. } | ClassifiedNode::InlineBinary { .. } => return None,
        }
    }
    Some(hash)
}

// ============================================================================
// Single-pass contiguous `lists:reverse/2` into the vacant young tail
// ============================================================================

pub(super) fn try_alloc_reverse_list_in_owner(
    owner: &mut RegionSetOwner,
    list_word: ExecutionWord,
    tail_word: ExecutionWord,
    max_cells: usize,
) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
    let max_cells = max_cells.min(39);
    let mut heads = [ExecutionWord::nil(); 40];
    let len = {
        let Some(core) = owner.core.as_deref() else {
            return Ok(None);
        };
        segment::qualify_word_in_core(owner, core, tail_word)?;
        if list_word == ExecutionWord::nil() {
            return Ok(Some((tail_word, 0)));
        }
        let mut literal_binding = None;
        let mut cur = list_word;
        let mut count = 0_usize;
        while cur != ExecutionWord::nil() {
            if count == max_cells {
                return Ok(None);
            }
            match cur.decode() {
                Ok(DecodedExecutionWord::Direct(reference))
                    if reference.kind() == DirectKind::Cons =>
                {
                    let Ok((space, start, DirectKind::Cons)) =
                        qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                    else {
                        return Ok(None);
                    };
                    let Some(live_words) = owner_read::direct_live_words(core, space) else {
                        return Ok(None);
                    };
                    let Some(end) = start.checked_add(2).filter(|&end| end <= live_words.len())
                    else {
                        return Ok(None);
                    };
                    if core
                        .direct(space)
                        .validate_interior_range(space, start + 1, end)
                        .is_err()
                    {
                        return Ok(None);
                    }
                    let Ok(head) = live_words[start].decode_execution() else {
                        return Ok(None);
                    };
                    let Ok(tail) = live_words[start + 1].decode_execution() else {
                        return Ok(None);
                    };
                    heads[count] = head;
                    count += 1;
                    cur = tail;
                }
                Ok(DecodedExecutionWord::External(reference))
                    if reference.kind() == ExternalKind::Cons =>
                {
                    let location = RelocationWordLocation::Root(0);
                    let (slot, area) = match literal_binding {
                        Some((binding, slot, area)) if binding == reference.owner_slot() => {
                            (slot, area)
                        }
                        _ => {
                            let Ok((slot, area)) =
                                LiteralAreaObjectView::binding_in_core(core, reference, location)
                            else {
                                return Ok(None);
                            };
                            literal_binding = Some((reference.owner_slot(), slot, area));
                            (slot, area)
                        }
                    };
                    let Ok(view) =
                        LiteralAreaObjectView::from_binding(slot, area, reference, location)
                    else {
                        return Ok(None);
                    };
                    let Ok(Some((head, tail))) = view.cons_fields(location) else {
                        return Ok(None);
                    };
                    heads[count] = head;
                    count += 1;
                    cur = tail;
                }
                _ => {
                    // Improper list or non-list: let the canonical BIF path raise badarg.
                    return Ok(None);
                }
            }
        }
        let words_needed = count
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(words_needed)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        count
    };

    let core = owner
        .core
        .as_deref_mut()
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let base = core.descriptor.young_len;
    let mut acc = tail_word;
    for (idx, &head) in heads[..len].iter().enumerate() {
        let cell_start = base + idx * 2;
        core.young.words[cell_start] = ObjectStorageWord::execution(head);
        core.young.words[cell_start + 1] = ObjectStorageWord::execution(acc);
        acc = segment::finish_young_direct_object(
            core,
            cell_start,
            2,
            DirectStartShape::Cons,
            DirectKind::Cons,
        )?;
    }
    Ok(Some((acc, len * 2)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ModuleLiteralActivationIdentity, ModuleLiteralInput, VmIdentityDomain,
        VmIdentityRuntimeOwner,
    };
    use core::num::NonZeroU64;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    fn with_owner(test: impl FnOnce(&SchedulerTermLease, &mut RegionSetOwner)) {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut young = FreshDirectInput::empty();
        young.capacity = 4096;
        let mut owner = RegionSetOwner::build(
            &lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 8,
            },
        )
        .unwrap();
        test(&lease, &mut owner);
        owner.close();
        domain.begin_close();
    }

    #[test]
    fn bounded_internal_hash_matches_semantic_stream_for_scalars_tuples_and_lists() {
        with_owner(|_, owner| {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let a =
                ExecutionWord::atom(crate::atom_registry::intern_atom(&Atom::known("a")).index())
                    .unwrap();
            let b =
                ExecutionWord::atom(crate::atom_registry::intern_atom(&Atom::known("b")).index())
                    .unwrap();
            let c =
                ExecutionWord::atom(crate::atom_registry::intern_atom(&Atom::known("c")).index())
                    .unwrap();
            let one = ExecutionWord::small(1).unwrap();
            let two = ExecutionWord::small(2).unwrap();
            let three = ExecutionWord::small(3).unwrap();
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let pos_zero = cursor.alloc_float(0.0).unwrap();
            let neg_zero = cursor.alloc_float(-0.0).unwrap();
            let bigint = cursor
                .alloc_bigint_limbs(FragmentBigIntSign::Negative, &[7, 9, 11])
                .unwrap();
            let first = cursor.alloc_tuple_from_slice(&[one, a]).unwrap();
            let second = cursor.alloc_tuple_from_slice(&[two, b]).unwrap();
            let third = cursor.alloc_tuple_from_slice(&[three, c]).unwrap();
            let inner = cursor.alloc_tuple_from_slice(&[second, third]).unwrap();
            let nested = cursor.alloc_tuple_from_slice(&[first, inner]).unwrap();
            let shallow = cursor.alloc_tuple_from_slice(&[a, third]).unwrap();
            let multi = cursor
                .alloc_tuple_from_slice(&[first, second, third])
                .unwrap();
            let float_tuple = cursor
                .alloc_tuple_from_slice(&[pos_zero, first, neg_zero])
                .unwrap();
            let mut hello = ExecutionWord::nil();
            for byte in b"hello".iter().rev() {
                hello = cursor
                    .alloc_cons(ExecutionWord::small(i64::from(*byte)).unwrap(), hello)
                    .unwrap();
            }
            let pair = cursor.alloc_tuple_from_slice(&[one, two]).unwrap();
            let improper = cursor
                .alloc_cons(ExecutionWord::small(300).unwrap(), b)
                .unwrap();
            let improper = cursor.alloc_cons(pair, improper).unwrap();
            let improper = cursor.alloc_cons(a, improper).unwrap();
            cursor.commit().unwrap();
            let source = LiveB5Source::from_qualified_core(segment.owner().live_header().unwrap());
            for word in [
                one,
                a,
                ExecutionWord::nil(),
                ExecutionWord::local_pid(7, 9).unwrap(),
                ExecutionWord::empty_tuple(),
                pos_zero,
                neg_zero,
                nested,
                shallow,
                multi,
                float_tuple,
                hello,
                improper,
                bigint,
            ] {
                let probe = PreparedProbe::new(&source, ProbeValueRef::Word(word));
                let semantic =
                    LiveRegionSemanticSource::from_open_source(segment.owner(), &source, word)
                        .unwrap();
                let expected = crate::execution_word::otp_internal_hash::otp_internal_hash_source(
                    &semantic,
                    semantic.root_value().unwrap(),
                )
                .unwrap();
                assert_eq!(
                    direct_otp_internal_hash_bounded(&source, &probe),
                    Some(expected),
                    "{word:?}"
                );
                assert_eq!(
                    direct_exact_equal_bounded(&source, word, &probe),
                    Some(true)
                );
            }
            let plus = PreparedProbe::new(&source, ProbeValueRef::Word(pos_zero));
            let minus = PreparedProbe::new(&source, ProbeValueRef::Word(neg_zero));
            assert_ne!(
                direct_otp_internal_hash_bounded(&source, &plus),
                direct_otp_internal_hash_bounded(&source, &minus)
            );
            assert_eq!(
                direct_exact_equal_bounded(&source, pos_zero, &minus),
                Some(false)
            );
        });
    }

    fn stage_key<'build>(
        builder: &mut TermBuilder<'build>,
        index: i64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let v = builder.atom(Atom::known("v"))?;
        let a = builder.atom(Atom::known("a"))?;
        let i = builder.small(index)?;
        let inner = builder.tuple(&[i, a])?;
        builder.tuple(&[v, inner])
    }

    #[test]
    fn bounded_hamt_resident_and_unbound_literal_probes_preserve_cold_directory() {
        with_owner(|lease, owner| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let pairs = (0..40)
                    .map(|index| Ok((stage_key(builder, index)?, builder.small(index)?)))
                    .collect::<Result<Vec<_>, RegionSetTermBuildRejection>>()?;
                let map = builder.canonical_map(
                    &pairs,
                    CanonicalMapBuildBudget::new(
                        40,
                        4096,
                        100_000_000,
                        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                    ),
                )?;
                let mut roots = vec![map];
                for index in 0..=40 {
                    roots.push(stage_key(builder, index)?);
                }
                let tuple = builder.tuple(&roots)?;
                builder.select_result(tuple)
            })
            .unwrap()
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, core::convert::Infallible>(crate::atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
            let root = owner
                .install_prepared_term_build(
                    lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
                .exported_root;
            let words = owner
                .with_owner_term_ref(root, |tuple| {
                    (0..42)
                        .map(|index| {
                            tuple
                                .with_tuple_element(index, |term| term.word)
                                .unwrap()
                                .unwrap()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap();
            let literals = (0..=40)
                .map(|index| {
                    EtfTerm::Tuple(vec![
                        EtfTerm::Atom(Atom::known("v")),
                        EtfTerm::Tuple(vec![
                            EtfTerm::Integer(index),
                            EtfTerm::Atom(Atom::known("a")),
                        ]),
                    ])
                })
                .collect::<Vec<_>>();
            let inputs = literals
                .iter()
                .map(ModuleLiteralInput::etf)
                .collect::<Vec<_>>();
            let cohort = lease
                .activate_module_literal_image(
                    &inputs,
                    ModuleLiteralActivationIdentity::new(
                        NonZeroU64::new(1).unwrap(),
                        NonZeroU64::new(1).unwrap(),
                    ),
                    |atom| {
                        Ok::<_, core::convert::Infallible>(crate::atom_registry::intern_atom(&atom))
                    },
                )
                .unwrap();
            let area = cohort.resident_literal_area().unwrap();
            let mut state = RegionSetSegmentState::default();
            let segment = owner.open_segment(&mut state);
            let before = segment.owner().live_header().unwrap().cold.len();
            for index in 0..=40 {
                let root = cohort
                    .public_literal_area_root(&cohort.roles()[index])
                    .unwrap();
                let expected = if index < 40 {
                    DirectMapLookupOutcome::Matched(Some(
                        ExecutionWord::small(index as i64).unwrap(),
                    ))
                } else {
                    DirectMapLookupOutcome::Absent
                };
                for key in [
                    DirectMapProbeKey::Resident(words[index + 1]),
                    DirectMapProbeKey::UnboundLiteral { area, root },
                ] {
                    assert_eq!(
                        segment.exact_map_lookup_bounded(words[0], key, true),
                        expected
                    );
                }
                segment
                    .with_term_ref_pair(words[0], words[index + 1], |map, key| {
                        let expected = if index < 40 {
                            RegionSetInlineMapQuery::Present(Some(
                                ExecutionWord::small(index as i64).unwrap(),
                            ))
                        } else {
                            RegionSetInlineMapQuery::Absent
                        };
                        assert_eq!(
                            map.exact_map_query_bounded(RegionSetInlineMapKey::Resident(&key)),
                            expected
                        );
                    })
                    .unwrap();
                assert_eq!(segment.owner().live_header().unwrap().cold.len(), before);
                assert!(
                    segment
                        .owner()
                        .live_header()
                        .unwrap()
                        .cold
                        .iter()
                        .all(|slot| !matches!(slot.record, ColdRecord::LiteralArea(_)))
                );
            }
        });
    }
}
