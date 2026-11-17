//! Sequential construction events filled by the common iterative writer.

use super::*;

/// Canonical identity owned by a construction source until its event is filled.
#[doc(hidden)]
pub enum YoungBuildIdentity {
    /// Receiving-domain canonical pid.
    Pid(crate::Pid),
    /// Receiving-domain canonical port.
    Port(crate::Port),
    /// Receiving-domain canonical ordinary reference.
    Reference(crate::Ref),
}

/// One pre-order construction event. Children follow in their declared order.
/// Borrowed payload bytes belong to the reader, independently of this heap.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum YoungBuildEvent<'bytes> {
    /// Canonical nil.
    Nil,
    /// A canonical Small integer.
    Small(i64),
    /// A canonical atom already admitted by the destination authority.
    Atom(&'bytes crate::AtomIndex),
    /// Canonical identity lent by the reader through this event's construction.
    Identity(&'bytes YoungBuildIdentity),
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
            Self::Identity(identity) => match identity {
                YoungBuildIdentity::Pid(value) => (
                    0,
                    usize::from(!value.is_internal()),
                    value.beam_heap_words() as usize,
                    0,
                ),
                YoungBuildIdentity::Port(value) => (0, 1, value.beam_heap_words() as usize, 0),
                YoungBuildIdentity::Reference(value) if value.is_internal() => {
                    (if value.ids().len() > 3 { 4 } else { 3 }, 0, 0, 0)
                }
                YoungBuildIdentity::Reference(value) => (0, 1, value.beam_heap_words() as usize, 0),
            },
            Self::Float(_) => (FLOAT_HEAP_WORDS, 0, 0, 0),
            Self::Integer { negative, digits } => {
                let layout = integer_layout(*negative, digits);
                if layout.small.is_some() {
                    (0, 0, 0, 0)
                } else {
                    (layout.limbs.checked_add(2).ok_or_else(capacity)?, 0, 0, 0)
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

struct BuildFrame {
    destination: CopyDestination,
    count: usize,
    next: usize,
    depth: u32,
}

enum BuildStep {
    Value(ExecutionWord),
    Frame(BuildFrame),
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
        // One logical debt survives every child, including a caught failure.
        self.incomplete = self
            .incomplete
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        match self.begin_stream_build(source, 0)? {
            BuildStep::Value(word) => {
                self.incomplete -= 1;
                Ok(word)
            }
            BuildStep::Frame(frame) => self.build_cursor_frames(source, frame),
        }
    }

    // Pre-order event sources have one sequential reader. Frames retain only
    // final destination fields and depth, without a persistent graph source.
    #[inline(never)]
    fn build_cursor_frames(
        &mut self,
        source: &mut dyn YoungBuildSource,
        frame: BuildFrame,
    ) -> Result<ExecutionWord, YoungAllocError> {
        if frame.count == 0 {
            let word = self.finish_copy_destination(frame.destination, 0, Some(source))?;
            self.incomplete -= 1;
            return Ok(word);
        }
        let mut depth = frame.depth;
        let mut frames = SmallVec::<[BuildFrame; 16]>::new();
        frames.push(frame);
        loop {
            let mut word = match self.begin_stream_build(source, depth)? {
                BuildStep::Value(word) => word,
                BuildStep::Frame(frame) if frame.count != 0 => {
                    depth = frame.depth;
                    frames
                        .try_reserve(1)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    frames.push(frame);
                    continue;
                }
                BuildStep::Frame(frame) => {
                    self.finish_copy_destination(frame.destination, 0, Some(source))?
                }
            };
            loop {
                let Some(parent) = frames.last_mut() else {
                    self.incomplete -= 1;
                    return Ok(word);
                };
                debug_assert!(self.qualify(&[word]).is_ok());
                self.write_copy_child(parent.destination, parent.next, word)?;
                parent.next += 1;
                if parent.next < parent.count {
                    depth = parent.depth;
                    break;
                }
                let complete = frames
                    .pop()
                    .expect("the original build frame remains present");
                word = self.finish_copy_destination(
                    complete.destination,
                    complete.count,
                    Some(source),
                )?;
            }
        }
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
        let sign = if negative {
            ResidentBigIntSign::Negative
        } else {
            ResidentBigIntSign::Positive
        };
        if layout.limbs == 0 || layout.bytes == 0 {
            return Err(invalid(()));
        }
        let limb_at = |chunk: &[u8]| {
            let mut limb = [0; 8];
            limb[..chunk.len()].copy_from_slice(chunk);
            u64::from_le_bytes(limb)
        };
        let low = limb_at(&digits[..layout.bytes.min(8)]);
        let high_start = (layout.limbs - 1) * 8;
        let high = limb_at(&digits[high_start..layout.bytes]);
        validate_canonical_bigint_bounds(sign, layout.limbs, low, high).map_err(invalid)?;
        self.alloc_validated_bigint_iter(
            sign,
            layout.limbs,
            digits[..layout.bytes].chunks(8).map(limb_at),
        )
    }

    fn begin_stream_build(
        &mut self,
        reader: &mut dyn YoungBuildSource,
        mut depth: u32,
    ) -> Result<BuildStep, YoungAllocError> {
        let (destination, count) = loop {
            break match reader.next(depth)? {
                YoungBuildEvent::List(0) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    continue;
                }
                YoungBuildEvent::Nil => return Ok(BuildStep::Value(ExecutionWord::nil())),
                YoungBuildEvent::Small(value) => return self.small(value).map(BuildStep::Value),
                YoungBuildEvent::Atom(atom) => {
                    return self
                        .owner
                        .atom_word(atom)
                        .map(BuildStep::Value)
                        .map_err(invalid);
                }
                YoungBuildEvent::Word(word) => {
                    self.qualify(&[word])?;
                    return Ok(BuildStep::Value(word));
                }
                YoungBuildEvent::Identity(identity) => match identity {
                    YoungBuildIdentity::Pid(identity) => {
                        return self.alloc_pid(identity).map(BuildStep::Value);
                    }
                    YoungBuildIdentity::Port(identity) => {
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
                            .alloc_cold_record(ColdRecord::Port(ResidentPortDescriptor {
                                identity,
                            }))
                            .map(BuildStep::Value);
                    }
                    YoungBuildIdentity::Reference(identity) => {
                        return self.alloc_reference(identity).map(BuildStep::Value);
                    }
                },
                YoungBuildEvent::Float(value) => {
                    return self.alloc_float(value).map(BuildStep::Value);
                }
                YoungBuildEvent::Integer { negative, digits } => {
                    return self
                        .alloc_integer_bytes(negative, digits)
                        .map(BuildStep::Value);
                }
                YoungBuildEvent::BitBinary { bytes, bit_len } => {
                    return self
                        .alloc_heap_bitstring(bytes, bit_len)
                        .map(BuildStep::Value);
                }
                YoungBuildEvent::Binary(bytes) => {
                    return self.alloc_heap_binary(bytes).map(BuildStep::Value);
                }
                YoungBuildEvent::String(bytes) => {
                    let mut tail = ExecutionWord::nil();
                    for byte in bytes.iter().rev() {
                        let head = self.small(i64::from(*byte))?;
                        tail = self.alloc_cons(head, tail)?;
                    }
                    return Ok(BuildStep::Value(tail));
                }
                YoungBuildEvent::Tuple(arity) => {
                    if arity == 0 {
                        return Ok(BuildStep::Value(ExecutionWord::empty_tuple()));
                    }
                    let (word, start) = self.reserve_nil_tuple(arity)?;
                    (
                        CopyDestination::Direct {
                            word,
                            first: start + 1,
                        },
                        arity,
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
                    let (root, first) = self.reserve_list_spine(length)?;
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
        Ok(BuildStep::Frame(BuildFrame {
            destination,
            count,
            next: 0,
            depth,
        }))
    }
}
