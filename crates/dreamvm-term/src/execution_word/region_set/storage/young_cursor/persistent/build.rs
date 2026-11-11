//! Sequential construction events filled by the common iterative writer.

use super::*;
use std::cell::RefCell;

/// One pre-order construction event. Children follow in their declared order.
/// Borrowed payload bytes belong to the reader, independently of this heap.
#[doc(hidden)]
pub enum YoungBuildEvent<'bytes> {
    /// Canonical nil.
    Nil,
    /// A canonical Small integer.
    Small(i64),
    /// A canonical atom already admitted by the destination authority.
    Atom(crate::AtomIndex),
    /// Receiving-domain canonical pid.
    Pid(crate::Pid),
    /// Receiving-domain canonical port.
    Port(crate::Port),
    /// Receiving-domain canonical ordinary reference.
    Reference(crate::Ref),
    /// Canonical global export identity, admitted by the caller's registry.
    ExternalFun {
        module: crate::AtomIndex,
        function: crate::AtomIndex,
        arity: u32,
    },
    /// Decoded closure metadata, followed by its capture values.
    LocalFun {
        module: crate::AtomIndex,
        arity: u8,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
        environment: usize,
    },
    /// One qualified immediate or previously completed value.
    Word(ExecutionWord),
    /// One finite float.
    Float(f64),
    /// Little-endian integer magnitude with an independent sign.
    Integer {
        negative: bool,
        digits: &'bytes [u8],
    },
    /// Exact visible bits copied from the supplied byte extent.
    BitBinary { bytes: &'bytes [u8], bit_len: u64 },
    /// Whole-byte payload copied into its final binary representation.
    Binary(&'bytes [u8]),
    /// Byte characters encoded as a proper list.
    String(&'bytes [u8]),
    /// Tuple fields follow in ascending ordinal order.
    Tuple(usize),
    /// A fresh declaration-order definition, followed by its field values.
    NativeRecord(usize),
    /// Module, name, export atom and declaration-order field names follow.
    NativeRecordDefinition(usize),
    /// Map keys and values follow in alternating wire order.
    Map(usize),
    /// List heads follow, then one tail, including for an empty prefix.
    List(usize),
}

/// Minimum physical admission for one event, excluding its children.
/// Large maps add their inner routing nodes after their keys are complete.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct YoungBuildLayout {
    /// Direct words known before child values determine map topology.
    pub direct_words: usize,
    /// New typed cold record seats.
    pub cold_slots: usize,
    /// Direct words plus actual cold-shell construction pressure.
    pub physical_words: usize,
    /// Following child events in source order.
    pub children: usize,
}

impl YoungBuildLayout {
    /// Admit a decoded local closure and its final capture array.
    /// # Errors
    /// Rejects an environment beyond the current BEAM arity bound.
    pub fn local_fun(environment: usize) -> Result<Self, RegionSetTermBuildRejection> {
        if environment > usize::from(u8::MAX) {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        Ok(Self {
            direct_words: 0,
            cold_slots: 1,
            physical_words: FunCarrier::Local
                .heap_words(environment)
                .ok_or(RegionSetTermBuildRejection::Capacity)?,
            children: environment,
        })
    }
}

struct IntegerLayout {
    bytes: usize,
    limbs: usize,
    small: Option<i64>,
}

fn integer_layout(negative: bool, digits: &[u8]) -> IntegerLayout {
    let bytes = digits
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last + 1);
    let limbs = bytes.div_ceil(8);
    let small = if bytes <= 8 {
        let mut raw = [0; 8];
        raw[..bytes].copy_from_slice(&digits[..bytes]);
        let magnitude = u64::from_le_bytes(raw);
        let value = if negative && magnitude == 1 << 63 {
            Some(i64::MIN)
        } else {
            i64::try_from(magnitude)
                .ok()
                .map(|value| if negative { -value } else { value })
        };
        value.filter(|value| ExecutionWord::small(*value).is_ok())
    } else {
        None
    };
    IntegerLayout {
        bytes,
        limbs,
        small,
    }
}

impl YoungBuildEvent<'_> {
    /// Compute admission using the writer's current representation.
    /// # Errors
    /// Rejects invalid extents or overflowing construction counts.
    pub fn layout(&self) -> Result<YoungBuildLayout, RegionSetTermBuildRejection> {
        let capacity = || RegionSetTermBuildRejection::Capacity;
        let (direct_words, cold_slots, cold_words, children) = match self {
            Self::Nil | Self::Small(_) | Self::Atom(_) | Self::Word(_) => (0, 0, 0, 0),
            Self::Pid(value) => (0, 1, value.beam_heap_words() as usize, 0),
            Self::Port(value) => (0, 1, value.beam_heap_words() as usize, 0),
            Self::Reference(value) => (0, 1, value.beam_heap_words() as usize, 0),
            Self::ExternalFun { .. } => (0, 1, 0, 0),
            Self::LocalFun { environment, .. } => return YoungBuildLayout::local_fun(*environment),
            Self::Float(_) => (0, 1, FLOAT_HEAP_WORDS, 0),
            Self::Integer { negative, digits } => {
                let layout = integer_layout(*negative, digits);
                if layout.small.is_some() {
                    (0, 0, 0, 0)
                } else {
                    (
                        0,
                        1,
                        normalized_bigint_heap_words(layout.limbs).ok_or_else(capacity)?,
                        0,
                    )
                }
            }
            Self::Binary(bytes) | Self::BitBinary { bytes, .. } => {
                if let Self::BitBinary { bit_len, .. } = self
                    && usize::try_from(bit_len.div_ceil(8)).ok() != Some(bytes.len())
                {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                if bytes.len() <= 64 {
                    (3 + bytes.len().div_ceil(8), 0, 0, 0)
                } else {
                    (6, 1, ORDINARY_BINARY_LEASE_HEAP_WORDS, 0)
                }
            }
            Self::String(bytes) => (bytes.len().checked_mul(2).ok_or_else(capacity)?, 0, 0, 0),
            Self::Tuple(arity) => (
                if *arity == 0 {
                    0
                } else {
                    arity.checked_add(1).ok_or_else(capacity)?
                },
                0,
                0,
                *arity,
            ),
            Self::NativeRecord(fields) => (
                0,
                1,
                fields
                    .checked_add(RECORD_INST_HEADER_WORDS)
                    .ok_or_else(capacity)?,
                fields.checked_add(1).ok_or_else(capacity)?,
            ),
            Self::NativeRecordDefinition(fields) => (
                fields
                    .checked_add(6)
                    .and_then(|words| {
                        if *fields == 0 {
                            Some(words)
                        } else {
                            words.checked_add(fields.checked_add(1)?)
                        }
                    })
                    .ok_or_else(capacity)?,
                0,
                0,
                fields.checked_add(3).ok_or_else(capacity)?,
            ),
            Self::Map(pairs) => (
                if *pairs <= 32 {
                    if *pairs == 0 {
                        3
                    } else {
                        pairs
                            .checked_mul(2)
                            .and_then(|n| n.checked_add(4))
                            .ok_or_else(capacity)?
                    }
                } else {
                    pairs.checked_mul(2).ok_or_else(capacity)?
                },
                0,
                0,
                pairs.checked_mul(2).ok_or_else(capacity)?,
            ),
            Self::List(length) => (
                length.checked_mul(2).ok_or_else(capacity)?,
                0,
                0,
                length.checked_add(1).ok_or_else(capacity)?,
            ),
        };
        Ok(YoungBuildLayout {
            direct_words,
            cold_slots,
            physical_words: direct_words.checked_add(cold_words).ok_or_else(capacity)?,
            children,
        })
    }
}

/// Source of one synchronous construction transaction.
#[doc(hidden)]
pub trait YoungBuildSource {
    /// Read one event at its actual compound nesting depth.
    /// # Errors
    /// Rejects malformed input or refused source admission.
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError>;

    /// Report a duplicate map key after the completed children are ordered.
    fn duplicate_map_key(&mut self) -> YoungAllocError {
        RegionSetTermBuildRejection::InvalidBuiltTerm.into()
    }
}

pub(super) type BuildSource<'a> = &'a RefCell<dyn YoungBuildSource + 'a>;

struct SourceLoan<'a>(&'a mut dyn YoungBuildSource);
impl YoungBuildSource for SourceLoan<'_> {
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError> {
        self.0.next(depth)
    }

    fn duplicate_map_key(&mut self) -> YoungAllocError {
        self.0.duplicate_map_key()
    }
}

impl YoungCursor<'_> {
    /// Fill one complete pre-order value without staging its child words.
    ///
    /// The cursor owns unfinished fields and the fallible traversal stack.
    /// The reader supplies only the next event; no reservation handle escapes.
    /// # Errors
    /// A source rejection or capacity miss leaves the transaction unpublished.
    #[doc(hidden)]
    pub fn build_from_source(
        &mut self,
        source: &mut dyn YoungBuildSource,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let source = RefCell::new(SourceLoan(source));
        self.copy_cursor_value(CopyValue::Build {
            source: &source,
            depth: 0,
        })
    }

    fn alloc_integer_bytes(
        &mut self,
        negative: bool,
        digits: &[u8],
    ) -> Result<ExecutionWord, YoungAllocError> {
        let layout = integer_layout(negative, digits);
        if let Some(value) = layout.small {
            return self.small(value);
        }
        self.next_cold_slot()?;
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(layout.limbs)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for bytes in digits[..layout.bytes].chunks(8) {
            let mut limb = [0; 8];
            limb[..bytes.len()].copy_from_slice(bytes);
            limbs.push(u64::from_le_bytes(limb));
        }
        let limbs = finish_exact_box(limbs, layout.limbs)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let sign = if negative {
            ResidentBigIntSign::Negative
        } else {
            ResidentBigIntSign::Positive
        };
        let record = ResidentBigIntDescriptor::new(sign, limbs).map_err(invalid)?;
        self.alloc_cold_record(ColdRecord::BigInt(record))
    }

    pub(super) fn begin_stream_build<'a>(
        &mut self,
        source: BuildSource<'a>,
        mut depth: u32,
    ) -> Result<CopyStep<'a>, YoungAllocError> {
        let mut reader = source.borrow_mut();
        let (destination, count) = loop {
            break match reader.next(depth)? {
                YoungBuildEvent::List(0) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    continue;
                }
                YoungBuildEvent::Nil => return Ok(CopyStep::Value(ExecutionWord::nil())),
                YoungBuildEvent::Small(value) => return self.small(value).map(CopyStep::Value),
                YoungBuildEvent::Atom(atom) => {
                    return self
                        .owner
                        .atom_word(&atom)
                        .map(CopyStep::Value)
                        .map_err(invalid);
                }
                YoungBuildEvent::Word(word) => {
                    self.qualify(&[word])?;
                    return Ok(CopyStep::Value(word));
                }
                YoungBuildEvent::Pid(identity) => {
                    if identity
                        .internal_domain()
                        .is_some_and(|vm| !self.core().marker.belongs_to_vm(vm))
                    {
                        return Err(RegionSetTermBuildRejection::PidIdentity.into());
                    }
                    let vm = self
                        .core()
                        .marker
                        .current_encode_identity_domain()
                        .map_err(RegionSetTermBuildRejection::TermDomain)?;
                    let identity = identity
                        .retained_in(&vm)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    return self
                        .alloc_cold_record(ColdRecord::Pid(ResidentPidDescriptor { identity }))
                        .map(CopyStep::Value);
                }
                YoungBuildEvent::Port(identity) => {
                    if identity
                        .internal_domain()
                        .is_some_and(|vm| !self.core().marker.belongs_to_vm(vm))
                    {
                        return Err(RegionSetTermBuildRejection::PortIdentity.into());
                    }
                    let vm = self
                        .core()
                        .marker
                        .current_encode_identity_domain()
                        .map_err(RegionSetTermBuildRejection::TermDomain)?;
                    let identity = identity
                        .retained_in(&vm)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    return self
                        .alloc_cold_record(ColdRecord::Port(ResidentPortDescriptor { identity }))
                        .map(CopyStep::Value);
                }
                YoungBuildEvent::Reference(identity) => {
                    if identity
                        .internal_domain()
                        .is_some_and(|vm| !self.core().marker.belongs_to_vm(vm))
                    {
                        return Err(RegionSetTermBuildRejection::RefIdentity.into());
                    }
                    let vm = self
                        .core()
                        .marker
                        .current_encode_identity_domain()
                        .map_err(RegionSetTermBuildRejection::TermDomain)?;
                    let identity = identity
                        .retained_in(&vm)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    return self
                        .alloc_cold_record(ColdRecord::Ref(ResidentRefDescriptor { identity }))
                        .map(CopyStep::Value);
                }
                YoungBuildEvent::ExternalFun {
                    module,
                    function,
                    arity,
                } => {
                    let fun = ResidentFunDescriptor {
                        module,
                        function,
                        creator: None,
                        children: ResidentChildren::new(Box::new([])),
                        new_uniq: None,
                        arity,
                        fun_label: u32::MAX,
                        index: 0,
                        old_index: 0,
                        old_uniq: 0,
                        carrier: FunCarrier::GlobalExport,
                    };
                    fun.validate_marker(&self.core().marker).map_err(invalid)?;
                    let record = ColdRecord::prepare(
                        ResidentDescriptorInput::Fun(fun),
                        &capture_allocator(),
                    )
                    .map_err(map_term_build_build_rejection)?;
                    return self.alloc_cold_record(record).map(CopyStep::Value);
                }
                YoungBuildEvent::LocalFun {
                    module,
                    arity,
                    index,
                    old_index,
                    old_uniq,
                    new_uniq,
                    environment,
                } => {
                    YoungBuildLayout::local_fun(environment)?;
                    let vm = self
                        .core()
                        .marker
                        .current_encode_identity_domain()
                        .map_err(RegionSetTermBuildRejection::TermDomain)?;
                    let creator = vm
                        .mint_pid(0, 0)
                        .map_err(|_| RegionSetTermBuildRejection::PidIdentity)?;
                    let fun = ResidentFunDescriptor {
                        module: module.clone(),
                        function: module,
                        creator: Some(creator),
                        children: ResidentChildren::new(self.copied_children_payload(environment)?),
                        new_uniq: Some(new_uniq),
                        arity: u32::from(arity),
                        fun_label: u32::MAX,
                        index,
                        old_index,
                        old_uniq,
                        carrier: FunCarrier::Local,
                    };
                    fun.validate_marker(&self.core().marker).map_err(invalid)?;
                    let record = ColdRecord::prepare(
                        ResidentDescriptorInput::Fun(fun),
                        &capture_allocator(),
                    )
                    .map_err(map_term_build_build_rejection)?;
                    let word = self.alloc_cold_record(record)?;
                    if environment == 0 {
                        return Ok(CopyStep::Value(word));
                    }
                    (self.copied_cold_destination(word)?, environment)
                }
                YoungBuildEvent::Float(value) => {
                    return self.alloc_float(value).map(CopyStep::Value);
                }
                YoungBuildEvent::Integer { negative, digits } => {
                    return self
                        .alloc_integer_bytes(negative, digits)
                        .map(CopyStep::Value);
                }
                YoungBuildEvent::BitBinary { bytes, bit_len } => {
                    return self
                        .alloc_heap_bitstring(bytes, bit_len)
                        .map(CopyStep::Value);
                }
                YoungBuildEvent::Binary(bytes) => {
                    return self.alloc_heap_binary(bytes).map(CopyStep::Value);
                }
                YoungBuildEvent::String(bytes) => {
                    let mut tail = ExecutionWord::nil();
                    for byte in bytes.iter().rev() {
                        let head = self.small(i64::from(*byte))?;
                        tail = self.alloc_cons(head, tail)?;
                    }
                    return Ok(CopyStep::Value(tail));
                }
                YoungBuildEvent::Tuple(arity) => {
                    let word = self.alloc_tuple_with(arity, |_, _| Ok(ExecutionWord::nil()))?;
                    if arity == 0 {
                        return Ok(CopyStep::Value(word));
                    }
                    (
                        CopyDestination::Direct {
                            word,
                            first: self.fresh_copy_index(word)? + 1,
                        },
                        arity,
                    )
                }
                YoungBuildEvent::NativeRecord(fields) => {
                    let count = fields
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let children = self.copied_children_payload(count)?;
                    let record = ResidentNativeRecordDescriptor::new(children).map_err(invalid)?;
                    let word = self.alloc_cold_record(ColdRecord::NativeRecord(record))?;
                    let CopyDestination::Cold { slot, .. } = self.copied_cold_destination(word)?
                    else {
                        return Err(invalid(()));
                    };
                    (CopyDestination::DecodedRecord { word, slot }, count)
                }
                YoungBuildEvent::NativeRecordDefinition(fields) => {
                    let destination = self.begin_decoded_record_definition(fields)?;
                    (
                        destination,
                        fields
                            .checked_add(3)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )
                }
                YoungBuildEvent::Map(pairs) => {
                    let destination = if pairs <= 32 {
                        self.begin_copied_flat_map(pairs, true)?
                    } else {
                        self.begin_decoded_map_leaves(pairs)?
                    };
                    (
                        destination,
                        pairs
                            .checked_mul(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )
                }
                YoungBuildEvent::List(length) => {
                    let count = length
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut root = ExecutionWord::nil();
                    let mut first = 0;
                    let mut previous = None;
                    for index in 0..length {
                        let word = self.alloc_cons(ExecutionWord::nil(), ExecutionWord::nil())?;
                        let start = self.fresh_copy_index(word)?;
                        if index == 0 {
                            root = word;
                            first = start;
                        }
                        if let Some(previous) = previous {
                            self.core_mut().young.words[previous + 1] =
                                ObjectStorageWord::execution(word);
                        }
                        previous = Some(start);
                    }
                    (
                        CopyDestination::List {
                            word: root,
                            first,
                            length,
                        },
                        count,
                    )
                }
            };
        };
        let depth = depth
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(CopyStep::Frame(CopyFrame {
            children: CopyChildren::Build { source, depth },
            destination,
            count,
            next: 0,
        }))
    }
}
