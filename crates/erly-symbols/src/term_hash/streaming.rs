//! Work-bounded event-stream portable hashing.
//!
//! Frame storage is bounded by [`PortableHashStream::try_reserve_events`]:
//! once a reservation succeeds, accepting that many events performs no
//! host allocation. Work within one event is still proportional to the
//! bytes it carries: atom, closure, and native-record name events hash
//! the whole supplied byte slice synchronously. Supplied name bytes must
//! already be canonical atom names -- valid UTF-8 within OTP's
//! 255-character cap, as [`Atom::from_utf8`](crate::Atom::from_utf8)
//! proves upstream -- and are hashed as given.

use alloc::vec::Vec;

use super::{
    FUNNY_NUMBER1, FUNNY_NUMBER2, FUNNY_NUMBER3, FUNNY_NUMBER4, FUNNY_NUMBER5, FUNNY_NUMBER6,
    FUNNY_NUMBER8, FUNNY_NUMBER9, FUNNY_NUMBER10, FUNNY_NUMBER11, FUNNY_NUMBER12, FUNNY_NUMBER13,
    FUNNY_NUMBER14, HCONST, HCONST_2, HCONST_3, HCONST_4, HCONST_5, HCONST_6, HCONST_7, HCONST_9,
    HCONST_10, HCONST_11, HCONST_12, HCONST_13, HCONST_14, HCONST_15, HCONST_16, HCONST_19,
    HCONST_23, Hash2Accumulator, HashError, LegacyAccumulator, NIL_DEF, NIL_SEED,
    SelectedBlockHash, atom_hash, hash_small_integer, hashable_record_field_count, invalid,
    legacy_hash_integer,
};

/// One of OTP's two portable term hash algorithms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortableHashAlgorithm {
    /// The `make_hash2` core used by `erlang:phash2/1,2`.
    Hash2,
    /// The frozen `make_hash` core used by `erlang:phash/2`.
    ///
    /// Native records are refused only while the legacy core itself walks
    /// the tree. Once a map is entered, the whole map subtree is hashed by
    /// the nested Hash2 authority, which accepts records carrying the
    /// caller's value-order metadata; a record reached outside a map is
    /// refused with [`HashError::LegacyNativeRecord`]. OTP delegates the
    /// same way, hashing records under a map with stored field values.
    Legacy,
}

/// One allocation-bounded semantic input event.
///
/// Compound children appear in their ordinary semantic order. Map events
/// contain alternating key and value children. Native-record field metadata
/// appears in definition order, followed by values in atom-table-index order.
#[derive(Clone, Copy, Debug)]
pub enum PortableHashEvent<'a> {
    /// One canonical machine integer.
    Integer(i64),
    /// Begin a normalized signed-magnitude integer.
    BeginBigInteger {
        /// Whether the mathematical value is negative.
        negative: bool,
        /// Exact little-endian 64-bit limb count.
        limb_count: usize,
    },
    /// One little-endian arbitrary-precision integer limb.
    BigIntegerLimb(u64),
    /// Finish the current arbitrary-precision integer.
    EndBigInteger,
    /// One finite IEEE-754 double.
    ///
    /// The engines here do not check finiteness: a producer must reject
    /// non-finite values at its own admission boundary (as the ETF float
    /// type and the VM ETF decoder do) before emitting this event.
    /// Signed zero is canonicalized to `+0.0` and the bit pattern is
    /// hashed.
    Float(f64),
    /// One atom's UTF-8 name bytes.
    Atom(&'a [u8]),
    /// The empty list.
    Nil,
    /// A process identifier's numeric id.
    Pid(u32),
    /// A port identifier's numeric id.
    Port(u64),
    /// A reference's first id word.
    Reference(u32),
    /// Begin a tuple.
    BeginTuple {
        /// Exact element count.
        arity: usize,
    },
    /// Begin one cons cell. Its head and tail follow.
    BeginCons,
    /// Begin one map. Alternating key and value children follow.
    BeginMap {
        /// Exact association count.
        pair_count: usize,
    },
    /// Begin one binary or partial bitstring.
    BeginBitString {
        /// Exact significant bit count.
        bit_len: u64,
    },
    /// One MSB-first bitstring chunk, held in the high bits of `bits`.
    ///
    /// `width` must be in `1..=64`, and every chunk except the final
    /// one must carry a multiple of 8 bits: only the chunk that
    /// reaches the declared
    /// [`BeginBitString`][Self::BeginBitString] `bit_len` may end
    /// mid-byte. Anything else is a terminal `Hash` rejection.
    BitStringChunk {
        /// Chunk bits.
        bits: u64,
        /// Significant high-bit count in `bits`.
        width: u8,
    },
    /// Finish the current binary or partial bitstring.
    EndBitString,
    /// Begin one local closure.
    BeginLocalFun {
        /// Defining module atom bytes.
        module: &'a [u8],
        /// Function-table index.
        index: u32,
        /// Legacy uniqueness word.
        old_uniq: u32,
        /// Exact captured environment size.
        env_len: usize,
    },
    /// Begin one external `fun M:F/A` value.
    BeginExternalFun {
        /// Defining module atom bytes.
        module: &'a [u8],
        /// Function atom bytes.
        function: &'a [u8],
        /// Declared arity.
        arity: u32,
    },
    /// Begin one OTP 29 native-record value.
    BeginNativeRecord {
        /// Defining module atom bytes.
        module: &'a [u8],
        /// Record-name atom bytes.
        name: &'a [u8],
        /// Whether the definition is exported.
        exported: bool,
        /// Exact field count.
        field_count: usize,
    },
    /// One definition-order native-record field name.
    NativeRecordField {
        /// Field-name atom bytes.
        name: &'a [u8],
    },
    /// Announce the atom-table index for the next native-record value.
    ///
    /// Announcements must be nondecreasing and follow all field
    /// metadata. Equal-index occurrences follow original definition order.
    /// This checks index order without retaining a field-sized allocation;
    /// the adapter remains responsible for each supplied value occurrence.
    NativeRecordValue {
        /// Runtime atom-table index of the field whose value follows.
        atom_table_index: u32,
    },
    /// Finish the current tuple, cons, map, fun, or native record.
    End,
}

/// Why event-stack capacity could not be prepared between resumptions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortableHashCapacityRejection {
    /// The requested event allowance overflowed the host index type.
    Overflow,
    /// The work-stack reservation failed: either the byte layout of
    /// the requested capacity is unrepresentable or the host allocator
    /// refused the growth.
    Storage,
    /// The stream already completed or failed.
    Terminal,
}

/// Why one event could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortableHashEventRejection {
    /// The stream needs one more frame than its active frame stack
    /// holds. No stream state changed: reserve and retry the same
    /// event.
    ///
    /// `required` is the live depth plus one of the stack the event
    /// pushes to. A legacy stream owns one stack itself and a second,
    /// nested stack while a map is open, so the same `required` value
    /// can refer to either; no selector is exposed. Passing `required`
    /// as the allowance to [`PortableHashStream::try_reserve_events`]
    /// always satisfies it.
    NeedCapacity {
        /// Required total frame capacity of the selected stack.
        required: usize,
    },
    /// The semantic stream was malformed or the value is unsupported.
    Hash(HashError),
    /// The stream already completed or failed.
    Terminal,
}

/// One source-free, resumable portable-hash continuation.
///
/// Call [`Self::try_reserve_events`] before feeding a source slice. Once that
/// succeeds, accepting that many events performs no host allocation.
pub struct PortableHashStream {
    state: StreamState,
    terminal: bool,
}

enum StreamState {
    Hash2(Hash2Stream),
    Legacy(LegacyStream),
}

impl PortableHashStream {
    /// Start one empty stream for the selected OTP algorithm.
    #[must_use]
    pub fn new(algorithm: PortableHashAlgorithm) -> Self {
        let state = match algorithm {
            PortableHashAlgorithm::Hash2 => StreamState::Hash2(Hash2Stream::new()),
            PortableHashAlgorithm::Legacy => StreamState::Legacy(LegacyStream::new()),
        };
        Self {
            state,
            terminal: false,
        }
    }

    /// Reserve enough frame storage for the next `event_allowance` events.
    ///
    /// Each event can open at most one structural frame. A successful call
    /// therefore makes the next allowance allocation-free even if every event
    /// begins a nested compound. A legacy stream pushes onto two stacks --
    /// its own and, while a map is open, a nested Hash2 stack -- so the
    /// reservation provisions both against the full allowance.
    pub fn try_reserve_events(
        &mut self,
        event_allowance: usize,
    ) -> Result<(), PortableHashCapacityRejection> {
        if self.terminal || self.is_complete() {
            return Err(PortableHashCapacityRejection::Terminal);
        }
        match &mut self.state {
            StreamState::Hash2(state) => state.reserve(event_allowance),
            StreamState::Legacy(state) => state.reserve(event_allowance),
        }
    }

    /// Accept one event without allocating.
    ///
    /// A [`PortableHashEventRejection::NeedCapacity`] outcome leaves every
    /// accumulator, cursor, and frame unchanged so the caller can reserve and
    /// retry the exact event.
    pub fn accept(
        &mut self,
        event: PortableHashEvent<'_>,
    ) -> Result<(), PortableHashEventRejection> {
        if self.terminal || self.is_complete() {
            return Err(PortableHashEventRejection::Terminal);
        }
        let result = match &mut self.state {
            StreamState::Hash2(state) => state.accept(event),
            StreamState::Legacy(state) => state.accept(event),
        };
        if matches!(result, Err(PortableHashEventRejection::Hash(_))) {
            self.terminal = true;
        }
        result
    }

    /// Return whether one complete root has been accepted.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        match &self.state {
            StreamState::Hash2(state) => state.complete,
            StreamState::Legacy(state) => state.complete,
        }
    }

    /// Consume a complete stream and return its full 32-bit hash word.
    ///
    /// A stream whose `accept` returned a `Hash` rejection is terminal
    /// and reports the same incomplete error here; the original
    /// rejection was returned by `accept`.
    pub fn finish(self) -> Result<u32, HashError> {
        if self.terminal || !self.is_complete() {
            return Err(invalid("portable hash event stream is incomplete"));
        }
        Ok(match self.state {
            StreamState::Hash2(state) => state.hash.hash,
            StreamState::Legacy(state) => state.hash.hash,
        })
    }
}

fn capacity(required: usize) -> PortableHashEventRejection {
    PortableHashEventRejection::NeedCapacity { required }
}

fn stream_error(detail: &'static str) -> PortableHashEventRejection {
    PortableHashEventRejection::Hash(invalid(detail))
}

fn event_opens_frame(event: &PortableHashEvent<'_>) -> bool {
    matches!(
        event,
        PortableHashEvent::BeginBigInteger { .. }
            | PortableHashEvent::BeginTuple { .. }
            | PortableHashEvent::BeginCons
            | PortableHashEvent::BeginMap { .. }
            | PortableHashEvent::BeginBitString { .. }
            | PortableHashEvent::BeginLocalFun { .. }
            | PortableHashEvent::BeginExternalFun { .. }
            | PortableHashEvent::BeginNativeRecord { .. }
    )
}

fn reserve_vec<T>(
    values: &mut Vec<T>,
    event_allowance: usize,
) -> Result<(), PortableHashCapacityRejection> {
    let required = values
        .len()
        .checked_add(event_allowance)
        .ok_or(PortableHashCapacityRejection::Overflow)?;
    if values.capacity() < required {
        values
            .try_reserve_exact(required - values.len())
            .map_err(|_| PortableHashCapacityRejection::Storage)?;
    }
    Ok(())
}

/// Fold one list-head byte into a cons frame's pending byte pack,
/// mixing each complete 4-byte group into the running hash.
fn pack_list_head_byte(
    packed: &mut u32,
    packed_len: &mut u8,
    hash: &mut Hash2Accumulator,
    byte: u32,
) {
    *packed = (*packed << 8).wrapping_add(byte);
    if *packed_len == 3 {
        hash.uint32_hash(*packed, HCONST_4);
        *packed = 0;
        *packed_len = 0;
    } else {
        *packed_len += 1;
    }
}

#[derive(Clone, Copy)]
enum ChildStage {
    Head,
    Tail,
    Done,
}

struct Hash2Stream {
    hash: Hash2Accumulator,
    xor_pairs: u32,
    frames: Vec<Hash2Frame>,
    started: bool,
    complete: bool,
}

enum Hash2Frame {
    Tuple {
        remaining: usize,
    },
    Cons {
        stage: ChildStage,
        packed: u32,
        packed_len: u8,
    },
    Map {
        remaining: usize,
        key_next: bool,
        saved_hash: u32,
        saved_xor: u32,
        fold_pairs: bool,
    },
    BigInteger(Hash2BigInteger),
    BitString(Hash2BitString),
    Fun {
        remaining: usize,
    },
    NativeRecord {
        definition: Hash2Accumulator,
        /// Declared field count, reported verbatim in diagnostics.
        field_count: usize,
        fields_remaining: usize,
        values_remaining: usize,
        definition_committed: bool,
        announced_value_index: Option<u32>,
        last_value_index: Option<u32>,
    },
}

struct Hash2BigInteger {
    negative: bool,
    expected: usize,
    seen: usize,
    first_limb: u64,
    last_nonzero_index: Option<usize>,
    last_nonzero_hash: u32,
    base_hash: u32,
    candidate: Hash2Accumulator,
    list_head_candidate: bool,
}

struct Hash2BitString {
    bit_len: u64,
    seen_bits: u64,
    full_len: u64,
    accepted_full: u64,
    tail_bits: u8,
    tail_value: Option<u8>,
    seed: u32,
    block_hasher: SelectedBlockHash,
}

impl Hash2Stream {
    fn new() -> Self {
        Self {
            hash: Hash2Accumulator::new(),
            xor_pairs: 0,
            frames: Vec::new(),
            started: false,
            complete: false,
        }
    }

    fn reserve(&mut self, event_allowance: usize) -> Result<(), PortableHashCapacityRejection> {
        reserve_vec(&mut self.frames, event_allowance)
    }

    fn has_frame_capacity(&self) -> Result<(), PortableHashEventRejection> {
        if self.frames.len() == self.frames.capacity() {
            Err(capacity(self.frames.len().saturating_add(1)))
        } else {
            Ok(())
        }
    }

    fn accept(&mut self, event: PortableHashEvent<'_>) -> Result<(), PortableHashEventRejection> {
        if event_opens_frame(&event) {
            self.has_frame_capacity()?;
        }
        match event {
            PortableHashEvent::BigIntegerLimb(limb) => return self.big_integer_limb(limb),
            PortableHashEvent::EndBigInteger => return self.end_big_integer(),
            PortableHashEvent::BitStringChunk { bits, width } => {
                return self.bit_string_chunk(bits, width);
            }
            PortableHashEvent::EndBitString => return self.end_bit_string(),
            PortableHashEvent::NativeRecordField { name } => {
                return self.native_record_field(name);
            }
            PortableHashEvent::NativeRecordValue { atom_table_index } => {
                return self.native_record_value(atom_table_index);
            }
            PortableHashEvent::End => return self.end_compound(),
            _ => {}
        }

        let list_head_big =
            matches!(event, PortableHashEvent::BeginBigInteger { .. }) && self.cons_expects_head();
        let prepared = self.prepare_child(&event, list_head_big);
        if prepared.suppress {
            return Ok(());
        }
        let inherited_pack = prepared.inherited_pack;
        self.start_term()?;
        match event {
            PortableHashEvent::Integer(value) => {
                hash_small_integer(&mut self.hash, value);
                self.complete_term()
            }
            PortableHashEvent::BeginBigInteger {
                negative,
                limb_count,
            } => {
                let mut candidate = Hash2Accumulator {
                    hash: self.hash.hash,
                };
                if list_head_big {
                    let (packed, packed_len) = inherited_pack;
                    if packed_len != 0 {
                        candidate.uint32_hash(packed, HCONST_4);
                    }
                }
                self.frames.push(Hash2Frame::BigInteger(Hash2BigInteger {
                    negative,
                    expected: limb_count,
                    seen: 0,
                    first_limb: 0,
                    last_nonzero_index: None,
                    last_nonzero_hash: candidate.hash,
                    base_hash: candidate.hash,
                    candidate,
                    list_head_candidate: list_head_big,
                }));
                Ok(())
            }
            PortableHashEvent::Float(value) => {
                let value = if value == 0.0 { 0.0 } else { value };
                let bits = value.to_bits();
                self.hash
                    .uint32_hash_2((bits >> 32) as u32, bits as u32, HCONST_12);
                self.complete_term()
            }
            PortableHashEvent::Atom(name) => {
                let value = atom_hash(name);
                if self.hash.hash == 0 {
                    self.hash.hash = value;
                } else {
                    self.hash.uint32_hash(value, HCONST_3);
                }
                self.complete_term()
            }
            PortableHashEvent::Nil => {
                if self.hash.hash == 0 {
                    self.hash.hash = NIL_SEED;
                } else {
                    self.hash.uint32_hash(NIL_DEF, HCONST_2);
                }
                self.complete_term()
            }
            PortableHashEvent::Pid(number) => {
                self.hash.uint32_hash(number, HCONST_5);
                self.complete_term()
            }
            PortableHashEvent::Port(number) => {
                self.hash
                    .uint32_hash_2(number as u32, (number >> 32) as u32, HCONST_6);
                self.complete_term()
            }
            PortableHashEvent::Reference(first) => {
                self.hash.uint32_hash(first, HCONST_7);
                self.complete_term()
            }
            PortableHashEvent::BeginTuple { arity } => {
                self.hash.uint32_hash(arity as u32, HCONST_9);
                self.frames.push(Hash2Frame::Tuple { remaining: arity });
                Ok(())
            }
            PortableHashEvent::BeginCons => {
                self.frames.push(Hash2Frame::Cons {
                    stage: ChildStage::Head,
                    packed: inherited_pack.0,
                    packed_len: inherited_pack.1,
                });
                Ok(())
            }
            PortableHashEvent::BeginMap { pair_count } => {
                self.hash.uint32_hash(pair_count as u32, HCONST_16);
                let saved_hash = self.hash.hash;
                let saved_xor = self.xor_pairs;
                let fold_pairs = pair_count != 0;
                if fold_pairs {
                    self.hash.hash = 0;
                    self.xor_pairs = 0;
                }
                self.frames.push(Hash2Frame::Map {
                    remaining: pair_count,
                    key_next: true,
                    saved_hash,
                    saved_xor,
                    fold_pairs,
                });
                Ok(())
            }
            PortableHashEvent::BeginBitString { bit_len } => {
                let full_len = (bit_len / 8) & 0xffff_ffff;
                let seed = HCONST_13.wrapping_add(self.hash.hash);
                self.frames.push(Hash2Frame::BitString(Hash2BitString {
                    bit_len,
                    seen_bits: 0,
                    full_len,
                    accepted_full: 0,
                    tail_bits: (bit_len % 8) as u8,
                    tail_value: None,
                    seed,
                    block_hasher: SelectedBlockHash::new(seed, full_len as usize),
                }));
                Ok(())
            }
            PortableHashEvent::BeginLocalFun {
                module,
                index,
                old_uniq,
                env_len,
            } => {
                self.hash
                    .uint32_hash_2(env_len as u32, atom_hash(module), HCONST);
                self.hash.uint32_hash_2(index, old_uniq, HCONST);
                self.frames.push(Hash2Frame::Fun { remaining: env_len });
                Ok(())
            }
            PortableHashEvent::BeginExternalFun {
                module,
                function,
                arity,
            } => {
                self.hash.uint32_hash_2(arity, atom_hash(module), HCONST);
                self.hash.uint32_hash(atom_hash(function), HCONST_14);
                self.frames.push(Hash2Frame::Fun { remaining: 0 });
                Ok(())
            }
            PortableHashEvent::BeginNativeRecord {
                module,
                name,
                exported,
                field_count,
            } => {
                let field_count = hashable_record_field_count(field_count)
                    .map_err(PortableHashEventRejection::Hash)?
                    as usize;
                let mut definition = Hash2Accumulator::new();
                // The definition tuple carries the module, name, export
                // flag, and the field-name tuple: field_count + 3 elements.
                definition.uint32_hash(field_count as u32 + 3, HCONST_9);
                hash_atom_stream(&mut definition, module);
                hash_atom_stream(&mut definition, name);
                hash_atom_stream(&mut definition, if exported { b"true" } else { b"false" });
                let definition_committed = field_count == 0;
                if definition_committed {
                    self.hash
                        .uint32_hash_2(field_count as u32, definition.hash, HCONST_23);
                }
                self.frames.push(Hash2Frame::NativeRecord {
                    definition,
                    field_count,
                    fields_remaining: field_count,
                    values_remaining: field_count,
                    definition_committed,
                    announced_value_index: None,
                    last_value_index: None,
                });
                Ok(())
            }
            PortableHashEvent::BigIntegerLimb(_)
            | PortableHashEvent::EndBigInteger
            | PortableHashEvent::BitStringChunk { .. }
            | PortableHashEvent::EndBitString
            | PortableHashEvent::NativeRecordField { .. }
            | PortableHashEvent::NativeRecordValue { .. }
            | PortableHashEvent::End => unreachable!(),
        }
    }

    fn start_term(&mut self) -> Result<(), PortableHashEventRejection> {
        if self.frames.is_empty() {
            if self.started {
                return Err(stream_error("portable hash stream has more than one root"));
            }
            self.started = true;
            return Ok(());
        }
        match self.frames.last().expect("nonempty") {
            Hash2Frame::Tuple { remaining } | Hash2Frame::Fun { remaining } if *remaining != 0 => {
                Ok(())
            }
            Hash2Frame::Cons {
                stage: ChildStage::Head | ChildStage::Tail,
                ..
            } => Ok(()),
            Hash2Frame::Map { remaining, .. } if *remaining != 0 => Ok(()),
            Hash2Frame::NativeRecord {
                fields_remaining: 0,
                values_remaining,
                definition_committed: true,
                announced_value_index: Some(_),
                ..
            } if *values_remaining != 0 => Ok(()),
            _ => Err(stream_error(
                "portable hash stream emitted an unexpected child",
            )),
        }
    }

    fn cons_expects_head(&self) -> bool {
        matches!(
            self.frames.last(),
            Some(Hash2Frame::Cons {
                stage: ChildStage::Head,
                ..
            })
        )
    }

    fn prepare_child(
        &mut self,
        event: &PortableHashEvent<'_>,
        defer_big_integer_head: bool,
    ) -> PreparedHash2Child {
        let Some(Hash2Frame::Cons {
            stage,
            packed,
            packed_len,
        }) = self.frames.last_mut()
        else {
            return PreparedHash2Child::normal();
        };
        match stage {
            ChildStage::Head => {
                if let PortableHashEvent::Integer(value) = event
                    && (0..=255).contains(value)
                {
                    pack_list_head_byte(packed, packed_len, &mut self.hash, *value as u32);
                    *stage = ChildStage::Tail;
                    return PreparedHash2Child {
                        inherited_pack: (0, 0),
                        suppress: true,
                    };
                }
                if defer_big_integer_head {
                    return PreparedHash2Child {
                        inherited_pack: (*packed, *packed_len),
                        suppress: false,
                    };
                }
                if *packed_len != 0 {
                    self.hash.uint32_hash(*packed, HCONST_4);
                    *packed = 0;
                    *packed_len = 0;
                }
            }
            ChildStage::Tail => {
                if matches!(event, PortableHashEvent::BeginCons) {
                    let inherited = (*packed, *packed_len);
                    *packed = 0;
                    *packed_len = 0;
                    return PreparedHash2Child {
                        inherited_pack: inherited,
                        suppress: false,
                    };
                }
                if *packed_len != 0 {
                    self.hash.uint32_hash(*packed, HCONST_4);
                    *packed = 0;
                    *packed_len = 0;
                }
            }
            ChildStage::Done => {}
        }
        PreparedHash2Child::normal()
    }

    fn complete_term(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(frame) = self.frames.last_mut() else {
            self.complete = true;
            return Ok(());
        };
        match frame {
            Hash2Frame::Tuple { remaining } | Hash2Frame::Fun { remaining } => {
                *remaining = remaining
                    .checked_sub(1)
                    .ok_or_else(|| stream_error("compound received too many children"))?;
            }
            Hash2Frame::Cons { stage, .. } => match stage {
                ChildStage::Head => *stage = ChildStage::Tail,
                ChildStage::Tail => *stage = ChildStage::Done,
                ChildStage::Done => {
                    return Err(stream_error("cons received too many children"));
                }
            },
            Hash2Frame::Map {
                remaining,
                key_next,
                ..
            } => {
                if *remaining == 0 {
                    return Err(stream_error("map received too many children"));
                }
                if *key_next {
                    *key_next = false;
                } else {
                    self.xor_pairs ^= self.hash.hash;
                    self.hash.hash = 0;
                    *key_next = true;
                    *remaining -= 1;
                }
            }
            Hash2Frame::NativeRecord {
                fields_remaining,
                values_remaining,
                definition_committed,
                announced_value_index,
                last_value_index,
                ..
            } => {
                if *fields_remaining != 0 || !*definition_committed {
                    return Err(stream_error(
                        "native-record value preceded its field metadata",
                    ));
                }
                *values_remaining = values_remaining
                    .checked_sub(1)
                    .ok_or_else(|| stream_error("native record received too many values"))?;
                *last_value_index = announced_value_index.take();
            }
            Hash2Frame::BigInteger(_) | Hash2Frame::BitString(_) => {
                return Err(stream_error("scalar frame received a child"));
            }
        }
        Ok(())
    }

    fn big_integer_limb(&mut self, limb: u64) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::BigInteger(state)) = self.frames.last_mut() else {
            return Err(stream_error("bignum limb appeared outside a bignum"));
        };
        if state.seen == state.expected {
            return Err(stream_error("bignum supplied too many limbs"));
        }
        if state.seen == 0 {
            state.first_limb = limb;
        }
        let constant = if state.negative { HCONST_10 } else { HCONST_11 };
        state
            .candidate
            .uint32_hash_2(limb as u32, (limb >> 32) as u32, constant);
        if limb != 0 {
            state.last_nonzero_index = Some(state.seen);
            state.last_nonzero_hash = state.candidate.hash;
        }
        state.seen += 1;
        Ok(())
    }

    fn end_big_integer(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::BigInteger(state)) = self.frames.pop() else {
            return Err(stream_error("bignum end appeared outside a bignum"));
        };
        if state.seen != state.expected {
            return Err(stream_error("bignum ended before all limbs arrived"));
        }
        let small = match state.last_nonzero_index {
            None => Some(0),
            Some(0) if state.negative && state.first_limb <= (1u64 << 59) => {
                Some(-(state.first_limb as i64))
            }
            Some(0) if !state.negative && state.first_limb <= ((1u64 << 59) - 1) => {
                Some(state.first_limb as i64)
            }
            _ => None,
        };
        if state.list_head_candidate
            && let Some(value) = small
            && (0..=255).contains(&value)
        {
            self.append_hash2_list_byte(value as u8)?;
        } else {
            if state.list_head_candidate {
                self.clear_hash2_list_pack()?;
            }
            if let Some(value) = small {
                let mut hash = Hash2Accumulator {
                    hash: state.base_hash,
                };
                hash_small_integer(&mut hash, value);
                self.hash = hash;
            } else {
                self.hash.hash = state.last_nonzero_hash;
            }
            self.complete_term()?;
        }
        Ok(())
    }

    fn append_hash2_list_byte(&mut self, byte: u8) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::Cons {
            stage: stage @ ChildStage::Head,
            packed,
            packed_len,
        }) = self.frames.last_mut()
        else {
            return Err(stream_error("byte-list head lost its cons frame"));
        };
        pack_list_head_byte(packed, packed_len, &mut self.hash, u32::from(byte));
        *stage = ChildStage::Tail;
        Ok(())
    }

    /// Clear the deferred list-head byte pack. The bignum head already
    /// folded these bytes into its candidate hash when it began, so
    /// clearing must not mix them into the live hash again; the next
    /// branch replaces the live hash wholesale.
    fn clear_hash2_list_pack(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::Cons {
            packed, packed_len, ..
        }) = self.frames.last_mut()
        else {
            return Err(stream_error("bignum list head lost its cons frame"));
        };
        *packed = 0;
        *packed_len = 0;
        Ok(())
    }

    fn bit_string_chunk(
        &mut self,
        mut bits: u64,
        width: u8,
    ) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::BitString(state)) = self.frames.last_mut() else {
            return Err(stream_error("bitstring chunk appeared outside a bitstring"));
        };
        if width == 0 || width > 64 {
            return Err(stream_error("bitstring chunk width is outside 1..=64"));
        }
        let next_seen = state
            .seen_bits
            .checked_add(u64::from(width))
            .ok_or_else(|| stream_error("bitstring length overflowed"))?;
        if next_seen > state.bit_len {
            return Err(stream_error("bitstring supplied too many bits"));
        }
        let mut remaining = width;
        let mut batch = [0_u8; 8];
        let mut batched = 0;
        while remaining >= 8 {
            let byte = (bits >> 56) as u8;
            bits <<= 8;
            remaining -= 8;
            if state.accepted_full + batched as u64 >= state.full_len {
                if state.tail_bits != 0 && state.tail_value.is_none() {
                    state.tail_value = Some(byte >> (8 - state.tail_bits));
                }
            } else {
                batch[batched] = byte;
                batched += 1;
            }
        }
        if batched > 0 {
            state.block_hasher.push(&batch[..batched]);
            state.accepted_full += batched as u64;
        }
        if remaining != 0 {
            // The partial chunk must land exactly on the declared bit
            // length. A tail already captured from a complete byte beyond
            // the masked block extent (bitstrings at or above 2^35 bits
            // wrap `full_len`) does not conflict with the final chunk: the
            // digest tail stays that captured byte, matching the direct
            // path and OTP's masked-extent selection.
            if next_seen != state.bit_len {
                return Err(stream_error("partial bitstring chunk was not final"));
            }
            if state.tail_value.is_none() {
                state.tail_value = Some((bits >> 56) as u8 >> (8 - remaining));
            }
        }
        state.seen_bits = next_seen;
        Ok(())
    }

    fn end_bit_string(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::BitString(state)) = self.frames.pop() else {
            return Err(stream_error("bitstring end appeared outside a bitstring"));
        };
        if state.seen_bits != state.bit_len || state.accepted_full != state.full_len {
            return Err(stream_error("bitstring ended before its declared length"));
        }
        self.hash.hash = if state.full_len != 0 || state.tail_bits != 0 {
            state
                .block_hasher
                .finish()
                .ok_or_else(|| stream_error("bitstring ended before its declared length"))?
        } else {
            state.seed
        };
        if state.tail_bits != 0 {
            let tail = state
                .tail_value
                .ok_or_else(|| stream_error("bitstring tail bits are missing"))?;
            self.hash
                .uint32_hash_2(u32::from(state.tail_bits), u32::from(tail), HCONST_15);
        }
        self.complete_term()
    }

    fn native_record_field(&mut self, name: &[u8]) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::NativeRecord {
            definition,
            fields_remaining,
            values_remaining,
            definition_committed,
            ..
        }) = self.frames.last_mut()
        else {
            return Err(stream_error(
                "native-record field appeared outside a native record",
            ));
        };
        if *fields_remaining == 0 || *definition_committed {
            return Err(stream_error("native record supplied too many field names"));
        }
        hash_atom_stream(definition, name);
        *fields_remaining -= 1;
        if *fields_remaining == 0 {
            self.hash
                .uint32_hash_2(*values_remaining as u32, definition.hash, HCONST_23);
            *definition_committed = true;
        }
        Ok(())
    }

    fn native_record_value(
        &mut self,
        atom_table_index: u32,
    ) -> Result<(), PortableHashEventRejection> {
        let Some(Hash2Frame::NativeRecord {
            field_count,
            fields_remaining: 0,
            values_remaining,
            definition_committed: true,
            announced_value_index,
            last_value_index,
            ..
        }) = self.frames.last_mut()
        else {
            return Err(stream_error(
                "native-record value order appeared before complete field metadata",
            ));
        };
        // Diagnostics carry the record's declared field count, not the
        // remaining work at the rejection point.
        let declared_field_count = *field_count;
        if *values_remaining == 0 || announced_value_index.is_some() {
            return Err(stream_error("native record supplied an extra value order"));
        }
        if last_value_index.is_some_and(|last| atom_table_index < last) {
            return Err(PortableHashEventRejection::Hash(
                HashError::NonPortableNativeRecordOrder {
                    field_count: declared_field_count,
                },
            ));
        }
        *announced_value_index = Some(atom_table_index);
        Ok(())
    }

    fn end_compound(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(frame) = self.frames.pop() else {
            return Err(stream_error("compound end appeared without a compound"));
        };
        match frame {
            Hash2Frame::Tuple { remaining } | Hash2Frame::Fun { remaining } if remaining == 0 => {}
            Hash2Frame::Cons {
                stage: ChildStage::Done,
                ..
            } => {}
            Hash2Frame::Map {
                remaining: 0,
                key_next: true,
                saved_hash,
                saved_xor,
                fold_pairs,
            } => {
                if fold_pairs {
                    let pair_hash = self.xor_pairs;
                    self.hash.hash = saved_hash;
                    self.hash.uint32_hash(pair_hash, HCONST_19);
                    self.xor_pairs = saved_xor;
                }
            }
            Hash2Frame::NativeRecord {
                fields_remaining: 0,
                values_remaining: 0,
                definition_committed: true,
                announced_value_index: None,
                ..
            } => {}
            Hash2Frame::BigInteger(_) | Hash2Frame::BitString(_) => {
                return Err(stream_error("scalar frame ended with a compound end"));
            }
            _ => return Err(stream_error("compound ended before all children arrived")),
        }
        self.complete_term()
    }
}

struct PreparedHash2Child {
    inherited_pack: (u32, u8),
    suppress: bool,
}

impl PreparedHash2Child {
    fn normal() -> Self {
        Self {
            inherited_pack: (0, 0),
            suppress: false,
        }
    }
}

fn hash_atom_stream(hash: &mut Hash2Accumulator, name: &[u8]) {
    let value = atom_hash(name);
    if hash.hash == 0 {
        hash.hash = value;
    } else {
        hash.uint32_hash(value, HCONST_3);
    }
}

struct LegacyStream {
    hash: LegacyAccumulator,
    frames: Vec<LegacyFrame>,
    nested_hash2: Hash2Stream,
    nested_active: bool,
    started: bool,
    complete: bool,
}

enum LegacyFrame {
    Tuple {
        remaining: usize,
        arity: u32,
    },
    Cons {
        stage: ChildStage,
        tail_is_cons: bool,
    },
    BigInteger(LegacyBigInteger),
    BitString(LegacyBitString),
    Fun {
        remaining: usize,
    },
}

struct LegacyBigInteger {
    negative: bool,
    expected: usize,
    seen: usize,
    first_limb: u64,
    last_nonzero_index: Option<usize>,
    prefix_before_last: LegacyAccumulator,
    tentative: LegacyAccumulator,
    last_nonzero: u64,
    list_head_candidate: bool,
    base_hash: u32,
}

struct LegacyBitString {
    bit_len: u64,
    seen_bits: u64,
    full_len: u64,
    accepted_full: u64,
    tail_bits: u8,
    tail_value: Option<u8>,
    hash: LegacyAccumulator,
}

impl LegacyStream {
    fn new() -> Self {
        Self {
            hash: LegacyAccumulator::new(),
            frames: Vec::new(),
            nested_hash2: Hash2Stream::new(),
            nested_active: false,
            started: false,
            complete: false,
        }
    }

    fn reserve(&mut self, event_allowance: usize) -> Result<(), PortableHashCapacityRejection> {
        reserve_vec(&mut self.frames, event_allowance)?;
        self.nested_hash2.reserve(event_allowance)
    }

    fn has_frame_capacity(
        &self,
        event: &PortableHashEvent<'_>,
    ) -> Result<(), PortableHashEventRejection> {
        if self.nested_active && event_opens_frame(event)
            || matches!(event, PortableHashEvent::BeginMap { .. })
        {
            if self.nested_hash2.frames.len() == self.nested_hash2.frames.capacity() {
                return Err(capacity(self.nested_hash2.frames.len().saturating_add(1)));
            }
        } else if event_opens_frame(event) && self.frames.len() == self.frames.capacity() {
            return Err(capacity(self.frames.len().saturating_add(1)));
        }
        Ok(())
    }

    fn accept(&mut self, event: PortableHashEvent<'_>) -> Result<(), PortableHashEventRejection> {
        self.has_frame_capacity(&event)?;
        if self.nested_active {
            self.nested_hash2.accept(event)?;
            if self.nested_hash2.complete {
                let hash2 = self.nested_hash2.hash.hash;
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER13)
                    .wrapping_add(FUNNY_NUMBER14)
                    .wrapping_add(hash2);
                self.nested_active = false;
                self.nested_hash2.reset();
                self.complete_term()?;
            }
            return Ok(());
        }
        match event {
            PortableHashEvent::BigIntegerLimb(limb) => return self.big_integer_limb(limb),
            PortableHashEvent::EndBigInteger => return self.end_big_integer(),
            PortableHashEvent::BitStringChunk { bits, width } => {
                return self.bit_string_chunk(bits, width);
            }
            PortableHashEvent::EndBitString => return self.end_bit_string(),
            PortableHashEvent::NativeRecordField { .. }
            | PortableHashEvent::NativeRecordValue { .. } => {
                return Err(PortableHashEventRejection::Hash(
                    HashError::LegacyNativeRecord,
                ));
            }
            PortableHashEvent::End => return self.end_compound(),
            _ => {}
        }

        let list_head_big =
            matches!(event, PortableHashEvent::BeginBigInteger { .. }) && self.cons_expects_head();
        let suppress_byte = self.prepare_child(&event);
        if suppress_byte {
            return Ok(());
        }
        self.start_term()?;
        match event {
            PortableHashEvent::Integer(value) => {
                legacy_hash_integer(&mut self.hash, value);
                self.complete_term()
            }
            PortableHashEvent::BeginBigInteger {
                negative,
                limb_count,
            } => {
                let base_hash = self.hash.hash;
                self.frames.push(LegacyFrame::BigInteger(LegacyBigInteger {
                    negative,
                    expected: limb_count,
                    seen: 0,
                    first_limb: 0,
                    last_nonzero_index: None,
                    prefix_before_last: LegacyAccumulator { hash: base_hash },
                    tentative: LegacyAccumulator { hash: base_hash },
                    last_nonzero: 0,
                    list_head_candidate: list_head_big,
                    base_hash,
                }));
                Ok(())
            }
            PortableHashEvent::Float(value) => {
                let value = if value == 0.0 { 0.0 } else { value };
                let bits = value.to_bits();
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER6)
                    .wrapping_add(bits as u32 ^ (bits >> 32) as u32);
                self.complete_term()
            }
            PortableHashEvent::Atom(name) => {
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(atom_hash(name));
                self.complete_term()
            }
            PortableHashEvent::Nil => {
                self.hash.hash = self.hash.hash.wrapping_mul(FUNNY_NUMBER3).wrapping_add(1);
                self.complete_term()
            }
            PortableHashEvent::Pid(number) => {
                self.hash
                    .uint32_hash_ret(number, FUNNY_NUMBER5, FUNNY_NUMBER6);
                self.complete_term()
            }
            PortableHashEvent::Port(number) => {
                let high = (number >> 32) as u32;
                if high != 0 {
                    self.hash.uint32_hash_step(high, FUNNY_NUMBER11);
                }
                self.hash
                    .uint32_hash_ret(number as u32, FUNNY_NUMBER9, FUNNY_NUMBER10);
                self.complete_term()
            }
            PortableHashEvent::Reference(first) => {
                self.hash
                    .uint32_hash_ret(first, FUNNY_NUMBER9, FUNNY_NUMBER10);
                self.complete_term()
            }
            PortableHashEvent::BeginTuple { arity } => {
                self.frames.push(LegacyFrame::Tuple {
                    remaining: arity,
                    arity: arity as u32,
                });
                Ok(())
            }
            PortableHashEvent::BeginCons => {
                self.frames.push(LegacyFrame::Cons {
                    stage: ChildStage::Head,
                    tail_is_cons: false,
                });
                Ok(())
            }
            PortableHashEvent::BeginMap { .. } => {
                self.nested_hash2.reset();
                self.nested_hash2.accept(event)?;
                self.nested_active = true;
                Ok(())
            }
            PortableHashEvent::BeginBitString { bit_len } => {
                self.frames.push(LegacyFrame::BitString(LegacyBitString {
                    bit_len,
                    seen_bits: 0,
                    full_len: bit_len / 8,
                    accepted_full: 0,
                    tail_bits: (bit_len % 8) as u8,
                    tail_value: None,
                    hash: LegacyAccumulator {
                        hash: self.hash.hash,
                    },
                }));
                Ok(())
            }
            PortableHashEvent::BeginLocalFun {
                module,
                index,
                old_uniq,
                env_len,
            } => {
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER10)
                    .wrapping_add(env_len as u32);
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(atom_hash(module));
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER2)
                    .wrapping_add(index);
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER2)
                    .wrapping_add(old_uniq);
                self.frames.push(LegacyFrame::Fun { remaining: env_len });
                Ok(())
            }
            PortableHashEvent::BeginExternalFun {
                module,
                function,
                arity,
            } => {
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER11)
                    .wrapping_add(arity);
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(atom_hash(module));
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(atom_hash(function));
                self.frames.push(LegacyFrame::Fun { remaining: 0 });
                Ok(())
            }
            PortableHashEvent::BeginNativeRecord { .. } => Err(PortableHashEventRejection::Hash(
                HashError::LegacyNativeRecord,
            )),
            PortableHashEvent::BigIntegerLimb(_)
            | PortableHashEvent::EndBigInteger
            | PortableHashEvent::BitStringChunk { .. }
            | PortableHashEvent::EndBitString
            | PortableHashEvent::NativeRecordField { .. }
            | PortableHashEvent::NativeRecordValue { .. }
            | PortableHashEvent::End => unreachable!(),
        }
    }

    fn start_term(&mut self) -> Result<(), PortableHashEventRejection> {
        if self.frames.is_empty() {
            if self.started {
                return Err(stream_error("portable hash stream has more than one root"));
            }
            self.started = true;
            return Ok(());
        }
        match self.frames.last().expect("nonempty") {
            LegacyFrame::Tuple { remaining, .. } | LegacyFrame::Fun { remaining }
                if *remaining != 0 =>
            {
                Ok(())
            }
            LegacyFrame::Cons {
                stage: ChildStage::Head | ChildStage::Tail,
                ..
            } => Ok(()),
            _ => Err(stream_error(
                "portable hash stream emitted an unexpected child",
            )),
        }
    }

    fn cons_expects_head(&self) -> bool {
        matches!(
            self.frames.last(),
            Some(LegacyFrame::Cons {
                stage: ChildStage::Head,
                ..
            })
        )
    }

    fn prepare_child(&mut self, event: &PortableHashEvent<'_>) -> bool {
        let Some(LegacyFrame::Cons {
            stage,
            tail_is_cons,
        }) = self.frames.last_mut()
        else {
            return false;
        };
        match stage {
            ChildStage::Head => {
                if let PortableHashEvent::Integer(value) = event
                    && (0..=255).contains(value)
                {
                    self.hash.hash = self
                        .hash
                        .hash
                        .wrapping_mul(FUNNY_NUMBER2)
                        .wrapping_add(*value as u32);
                    *stage = ChildStage::Tail;
                    return true;
                }
            }
            ChildStage::Tail => {
                *tail_is_cons = matches!(event, PortableHashEvent::BeginCons);
            }
            ChildStage::Done => {}
        }
        false
    }

    fn complete_term(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(frame) = self.frames.last_mut() else {
            self.complete = true;
            return Ok(());
        };
        match frame {
            LegacyFrame::Tuple { remaining, .. } | LegacyFrame::Fun { remaining } => {
                *remaining = remaining
                    .checked_sub(1)
                    .ok_or_else(|| stream_error("compound received too many children"))?;
            }
            LegacyFrame::Cons {
                stage,
                tail_is_cons,
            } => match stage {
                ChildStage::Head => *stage = ChildStage::Tail,
                ChildStage::Tail => {
                    if !*tail_is_cons {
                        self.hash.hash = self.hash.hash.wrapping_mul(FUNNY_NUMBER8);
                    }
                    *stage = ChildStage::Done;
                }
                ChildStage::Done => {
                    return Err(stream_error("cons received too many children"));
                }
            },
            LegacyFrame::BigInteger(_) | LegacyFrame::BitString(_) => {
                return Err(stream_error("scalar frame received a child"));
            }
        }
        Ok(())
    }

    fn big_integer_limb(&mut self, limb: u64) -> Result<(), PortableHashEventRejection> {
        let Some(LegacyFrame::BigInteger(state)) = self.frames.last_mut() else {
            return Err(stream_error("bignum limb appeared outside a bignum"));
        };
        if state.seen == state.expected {
            return Err(stream_error("bignum supplied too many limbs"));
        }
        if state.seen == 0 {
            state.first_limb = limb;
        }
        if limb != 0 {
            state.prefix_before_last.hash = state.tentative.hash;
            state.last_nonzero = limb;
            state.last_nonzero_index = Some(state.seen);
        }
        legacy_hash_full_limb(&mut state.tentative, limb);
        state.seen += 1;
        Ok(())
    }

    fn end_big_integer(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(LegacyFrame::BigInteger(state)) = self.frames.pop() else {
            return Err(stream_error("bignum end appeared outside a bignum"));
        };
        if state.seen != state.expected {
            return Err(stream_error("bignum ended before all limbs arrived"));
        }
        let small = match state.last_nonzero_index {
            None => Some(0),
            Some(0) if state.negative && state.first_limb <= (1u64 << 59) => {
                Some(-(state.first_limb as i64))
            }
            Some(0) if !state.negative && state.first_limb <= ((1u64 << 59) - 1) => {
                Some(state.first_limb as i64)
            }
            _ => None,
        };
        if state.list_head_candidate
            && let Some(value) = small
            && (0..=255).contains(&value)
        {
            self.hash.hash = state
                .base_hash
                .wrapping_mul(FUNNY_NUMBER2)
                .wrapping_add(value as u32);
            let Some(LegacyFrame::Cons { stage, .. }) = self.frames.last_mut() else {
                return Err(stream_error("byte-list head lost its cons frame"));
            };
            *stage = ChildStage::Tail;
            return Ok(());
        }
        self.hash.hash = state.base_hash;
        if let Some(value) = small {
            legacy_hash_integer(&mut self.hash, value);
        } else {
            self.hash = state.prefix_before_last;
            legacy_hash_last_limb(&mut self.hash, state.last_nonzero);
            self.hash.hash = self.hash.hash.wrapping_mul(if state.negative {
                FUNNY_NUMBER4
            } else {
                FUNNY_NUMBER3
            });
        }
        self.complete_term()
    }

    fn bit_string_chunk(
        &mut self,
        mut bits: u64,
        width: u8,
    ) -> Result<(), PortableHashEventRejection> {
        let Some(LegacyFrame::BitString(state)) = self.frames.last_mut() else {
            return Err(stream_error("bitstring chunk appeared outside a bitstring"));
        };
        if width == 0 || width > 64 {
            return Err(stream_error("bitstring chunk width is outside 1..=64"));
        }
        let next_seen = state
            .seen_bits
            .checked_add(u64::from(width))
            .ok_or_else(|| stream_error("bitstring length overflowed"))?;
        if next_seen > state.bit_len {
            return Err(stream_error("bitstring supplied too many bits"));
        }
        let mut remaining = width;
        while remaining >= 8 {
            let byte = (bits >> 56) as u8;
            if state.accepted_full < state.full_len {
                state.hash.hash = state
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(u32::from(byte));
                state.accepted_full += 1;
            }
            bits <<= 8;
            remaining -= 8;
        }
        if remaining != 0 {
            if next_seen != state.bit_len || state.tail_value.is_some() {
                return Err(stream_error("partial bitstring chunk was not final"));
            }
            state.tail_value = Some((bits >> 56) as u8 >> (8 - remaining));
        }
        state.seen_bits = next_seen;
        Ok(())
    }

    fn end_bit_string(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(LegacyFrame::BitString(mut state)) = self.frames.pop() else {
            return Err(stream_error("bitstring end appeared outside a bitstring"));
        };
        if state.seen_bits != state.bit_len || state.accepted_full != state.full_len {
            return Err(stream_error("bitstring ended before its declared length"));
        }
        if state.tail_bits != 0 {
            let tail = state
                .tail_value
                .ok_or_else(|| stream_error("bitstring tail bits are missing"))?;
            state.hash.hash = state
                .hash
                .hash
                .wrapping_mul(FUNNY_NUMBER1)
                .wrapping_add(u32::from(tail))
                .wrapping_mul(FUNNY_NUMBER12)
                .wrapping_add(u32::from(state.tail_bits));
        }
        state.hash.hash = state
            .hash
            .hash
            .wrapping_mul(FUNNY_NUMBER4)
            .wrapping_add(state.full_len as u32);
        self.hash = state.hash;
        self.complete_term()
    }

    fn end_compound(&mut self) -> Result<(), PortableHashEventRejection> {
        let Some(frame) = self.frames.pop() else {
            return Err(stream_error("compound end appeared without a compound"));
        };
        match frame {
            LegacyFrame::Tuple {
                remaining: 0,
                arity,
            } => {
                self.hash.hash = self
                    .hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER9)
                    .wrapping_add(arity);
            }
            LegacyFrame::Cons {
                stage: ChildStage::Done,
                ..
            }
            | LegacyFrame::Fun { remaining: 0 } => {}
            LegacyFrame::BigInteger(_) | LegacyFrame::BitString(_) => {
                return Err(stream_error("scalar frame ended with a compound end"));
            }
            _ => return Err(stream_error("compound ended before all children arrived")),
        }
        self.complete_term()
    }
}

impl Hash2Stream {
    fn reset(&mut self) {
        self.hash.hash = 0;
        self.xor_pairs = 0;
        self.frames.clear();
        self.started = false;
        self.complete = false;
    }
}

fn legacy_hash_full_limb(hash: &mut LegacyAccumulator, limb: u64) {
    for byte in limb.to_le_bytes() {
        hash.hash = hash
            .hash
            .wrapping_mul(FUNNY_NUMBER2)
            .wrapping_add(u32::from(byte));
    }
}

fn legacy_hash_last_limb(hash: &mut LegacyAccumulator, limb: u64) {
    let bytes = limb.to_le_bytes();
    let count = if limb <= u64::from(u32::MAX) { 4 } else { 8 };
    for byte in &bytes[..count] {
        hash.hash = hash
            .hash
            .wrapping_mul(FUNNY_NUMBER2)
            .wrapping_add(u32::from(*byte));
    }
}

#[cfg(test)]
mod tests {
    use alloc::borrow::Cow;

    use super::super::{
        BigInteger, BitString, RecordField, RecordValueOrder, TermSource, TermView, block_hash,
        make_hash, make_hash2,
    };

    use super::*;
    use std::vec;

    struct OracleSource;

    struct BigSource {
        negative: bool,
        bytes: Vec<u8>,
    }

    struct NativeRecordSource;

    #[test]
    fn legacy_native_record_matches_otp() {
        // OTP 29.1.2: records:create(m, r, [{Late,99},{Early,22}], #{is_exported=>true}),
        // with hash_probe_early interned before hash_probe_late.
        assert_eq!(
            super::super::phash_range(&NativeRecordSource, 1 << 32),
            Ok(Some(1_002_727_028))
        );
    }

    impl<'a> TermSource<'a> for NativeRecordSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            Ok(match node {
                0 => TermView::NativeRecord {
                    module: b"m",
                    name: b"r",
                    exported: true,
                    field_count: 2,
                    value_order: RecordValueOrder::AtomTableIndex,
                },
                1 => TermView::Integer(99),
                2 => TermView::Integer(22),
                _ => return Err(invalid("unknown native-record node")),
            })
        }

        fn record_field(
            &'a self,
            node: Self::Node,
            index: usize,
        ) -> Option<RecordField<'a, Self::Node>> {
            match (node, index) {
                (0, 0) => Some(RecordField {
                    name: b"hash_probe_late",
                    atom_table_index: Some(9),
                    value: 1,
                }),
                (0, 1) => Some(RecordField {
                    name: b"hash_probe_early",
                    atom_table_index: Some(2),
                    value: 2,
                }),
                _ => None,
            }
        }
    }

    impl<'a> TermSource<'a> for BigSource {
        type Node = ();

        fn root(&'a self) -> Self::Node {}

        fn view(&'a self, (): Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            Ok(TermView::BigInteger(BigInteger {
                negative: self.negative,
                magnitude_le: Cow::Borrowed(&self.bytes),
            }))
        }
    }

    impl<'a> TermSource<'a> for OracleSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            Ok(match node {
                0 => TermView::Tuple { arity: 5 },
                1 => TermView::Atom(b"alpha"),
                2 => TermView::Cons { head: 3, tail: 4 },
                3 => TermView::Integer(1),
                4 => TermView::Cons { head: 5, tail: 6 },
                5 => TermView::Integer(2),
                6 => TermView::Nil,
                7 => TermView::Map { size: 2 },
                8 => TermView::Atom(b"x"),
                9 => TermView::Integer(9),
                10 => TermView::Integer(2),
                11 => TermView::Tuple { arity: 1 },
                12 => TermView::Float(3.5),
                13 => TermView::BitString(BitString {
                    bytes: Cow::Borrowed(&[0xab, 0xcd, 0xe0]),
                    bit_len: 20,
                }),
                14 => TermView::Integer(-9),
                _ => return Err(invalid("unknown oracle node")),
            })
        }

        fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
            match (node, index) {
                (0, 0..=4) => Some([1, 2, 7, 13, 14][index]),
                (11, 0) => Some(12),
                _ => None,
            }
        }

        fn map_pair(&'a self, node: Self::Node, index: usize) -> Option<(Self::Node, Self::Node)> {
            match (node, index) {
                (7, 0) => Some((8, 9)),
                (7, 1) => Some((10, 11)),
                _ => None,
            }
        }
    }

    fn run(
        algorithm: PortableHashAlgorithm,
        events: &[PortableHashEvent<'_>],
        slice: usize,
    ) -> u32 {
        let mut stream = PortableHashStream::new(algorithm);
        let mut consumed = 0;
        for chunk in events.chunks(slice) {
            stream.try_reserve_events(chunk.len()).expect("reserve");
            for event in chunk.iter().copied() {
                stream
                    .accept(event)
                    .unwrap_or_else(|error| panic!("event {consumed} {event:?}: {error:?}"));
                consumed += 1;
            }
        }
        stream.finish().expect("complete")
    }

    fn streamed_binary_hash(bytes: &[u8], chunk_bytes: usize) -> u32 {
        let mut events = vec![PortableHashEvent::BeginBitString {
            bit_len: (bytes.len() as u64) * 8,
        }];
        for chunk in bytes.chunks(chunk_bytes) {
            let mut bits = [0_u8; 8];
            bits[..chunk.len()].copy_from_slice(chunk);
            events.push(PortableHashEvent::BitStringChunk {
                bits: u64::from_be_bytes(bits),
                width: (chunk.len() * 8) as u8,
            });
        }
        events.push(PortableHashEvent::EndBitString);
        run(PortableHashAlgorithm::Hash2, &events, 1)
    }

    #[test]
    fn streamed_binary_hash_matches_block_boundaries() {
        let bytes = (1_u8..=36).collect::<Vec<_>>();
        for len in 0..=bytes.len() {
            let input = &bytes[..len];
            let expected = if input.is_empty() {
                HCONST_13
            } else {
                block_hash(input, HCONST_13)
            };
            for chunk_bytes in 1..=8 {
                assert_eq!(
                    streamed_binary_hash(input, chunk_bytes),
                    expected,
                    "binary length {len}, chunk bytes {chunk_bytes}"
                );
            }
        }
    }

    #[test]
    fn streamed_binary_hash_matches_otp_29_sendfile_vectors() {
        // Recorded from an OTP 29.0.5 capture and re-verified against the
        // pinned OTP 29.1.2: erlang:phash2(Binary, 1 bsl 32). The short
        // payloads exercise c's final bytes in erl_term_hashing.c.
        let payload = b"sendfile-payload-0123456789ABCDEF";
        let cases: &[(&[u8], u32)] = &[
            (b"", 147_926_629),
            (&payload[8..18], 4_254_480_966),
            (payload, 1_132_147_335),
        ];
        for &(bytes, expected) in cases {
            for chunk_bytes in 1..=8 {
                assert_eq!(streamed_binary_hash(bytes, chunk_bytes), expected);
            }
        }
    }

    #[test]
    fn compound_capacity_refusal_does_not_consume_the_event() {
        let mut stream = PortableHashStream::new(PortableHashAlgorithm::Hash2);
        assert_eq!(
            stream.accept(PortableHashEvent::BeginTuple { arity: 1 }),
            Err(PortableHashEventRejection::NeedCapacity { required: 1 })
        );
        stream.try_reserve_events(1).unwrap();
        stream
            .accept(PortableHashEvent::BeginTuple { arity: 1 })
            .unwrap();
        stream.accept(PortableHashEvent::Integer(7)).unwrap();
        stream.accept(PortableHashEvent::End).unwrap();

        let mut direct = Hash2Accumulator::new();
        direct.uint32_hash(1, HCONST_9);
        hash_small_integer(&mut direct, 7);
        assert_eq!(stream.finish().unwrap(), direct.hash);
    }

    #[test]
    fn capacity_retry_works_from_a_populated_parent() {
        // Hash2: fill to actual Vec capacity (which an allocator may round up
        // past 2), verify the refusal reports live depth + 1, then reserve and retry.
        let mut stream = PortableHashStream::new(PortableHashAlgorithm::Hash2);
        stream.try_reserve_events(2).unwrap();
        let cap = match &stream.state {
            StreamState::Hash2(s) => s.frames.capacity(),
            StreamState::Legacy(_) => unreachable!(),
        };
        assert!(cap >= 2);
        let extra = cap - 2;
        let mut tuple_events = vec![
            PortableHashEvent::BeginTuple { arity: 1 },
            PortableHashEvent::BeginCons,
        ];
        stream
            .accept(PortableHashEvent::BeginTuple { arity: 1 })
            .unwrap();
        stream.accept(PortableHashEvent::BeginCons).unwrap();
        for _ in 0..extra {
            tuple_events.push(PortableHashEvent::BeginTuple { arity: 1 });
            stream
                .accept(PortableHashEvent::BeginTuple { arity: 1 })
                .unwrap();
        }
        assert_eq!(
            stream.accept(PortableHashEvent::BeginTuple { arity: 1 }),
            Err(PortableHashEventRejection::NeedCapacity { required: cap + 1 })
        );
        stream.try_reserve_events(cap + 1).unwrap();
        for ev in [
            PortableHashEvent::BeginTuple { arity: 1 },
            PortableHashEvent::Integer(7),
            PortableHashEvent::End,
        ] {
            tuple_events.push(ev);
            stream.accept(ev).unwrap();
        }
        for _ in 0..extra {
            tuple_events.push(PortableHashEvent::End);
            stream.accept(PortableHashEvent::End).unwrap();
        }
        for ev in [
            PortableHashEvent::Nil,
            PortableHashEvent::End,
            PortableHashEvent::End,
        ] {
            tuple_events.push(ev);
            stream.accept(ev).unwrap();
        }
        // A complete (but not finished) stream refuses further
        // reservations outright.
        assert_eq!(
            stream.try_reserve_events(1),
            Err(PortableHashCapacityRejection::Terminal)
        );

        // Legacy: inside a map the refusal comes from the nested Hash2
        // stack, filled to its actual allocated capacity.
        let mut legacy = PortableHashStream::new(PortableHashAlgorithm::Legacy);
        legacy.try_reserve_events(1).unwrap();
        let ncap = match &legacy.state {
            StreamState::Legacy(s) => s.nested_hash2.frames.capacity(),
            StreamState::Hash2(_) => unreachable!(),
        };
        assert!(ncap >= 1);
        let nextra = ncap - 1;
        let mut map_events = vec![
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::Atom(b"k"),
        ];
        legacy
            .accept(PortableHashEvent::BeginMap { pair_count: 1 })
            .unwrap();
        legacy.accept(PortableHashEvent::Atom(b"k")).unwrap();
        for _ in 0..nextra {
            map_events.push(PortableHashEvent::BeginTuple { arity: 1 });
            legacy
                .accept(PortableHashEvent::BeginTuple { arity: 1 })
                .unwrap();
        }
        assert_eq!(
            legacy.accept(PortableHashEvent::BeginTuple { arity: 1 }),
            Err(PortableHashEventRejection::NeedCapacity { required: ncap + 1 })
        );
        legacy.try_reserve_events(ncap + 1).unwrap();
        for ev in [
            PortableHashEvent::BeginTuple { arity: 1 },
            PortableHashEvent::Integer(4),
            PortableHashEvent::End,
        ] {
            map_events.push(ev);
            legacy.accept(ev).unwrap();
        }
        for _ in 0..nextra {
            map_events.push(PortableHashEvent::End);
            legacy.accept(PortableHashEvent::End).unwrap();
        }
        map_events.push(PortableHashEvent::End);
        legacy.accept(PortableHashEvent::End).unwrap();
        assert_eq!(
            legacy.try_reserve_events(1),
            Err(PortableHashCapacityRejection::Terminal)
        );

        assert_eq!(
            stream.finish().unwrap(),
            run(
                PortableHashAlgorithm::Hash2,
                &tuple_events,
                tuple_events.len()
            )
        );
        assert_eq!(
            legacy.finish().unwrap(),
            run(PortableHashAlgorithm::Legacy, &map_events, map_events.len())
        );
    }

    #[test]
    fn resumptions_preserve_hash2_and_legacy_schedules() {
        let events = [
            PortableHashEvent::BeginTuple { arity: 5 },
            PortableHashEvent::Atom(b"alpha"),
            PortableHashEvent::BeginCons,
            PortableHashEvent::Integer(1),
            PortableHashEvent::BeginCons,
            PortableHashEvent::Integer(2),
            PortableHashEvent::Nil,
            PortableHashEvent::End,
            PortableHashEvent::End,
            PortableHashEvent::BeginMap { pair_count: 2 },
            PortableHashEvent::Atom(b"x"),
            PortableHashEvent::Integer(9),
            PortableHashEvent::Integer(2),
            PortableHashEvent::BeginTuple { arity: 1 },
            PortableHashEvent::Float(3.5),
            PortableHashEvent::End,
            PortableHashEvent::End,
            PortableHashEvent::BeginBitString { bit_len: 20 },
            PortableHashEvent::BitStringChunk {
                bits: 0xab_cd_e0_00_00_00_00_00,
                width: 20,
            },
            PortableHashEvent::EndBitString,
            PortableHashEvent::Integer(-9),
            PortableHashEvent::End,
        ];

        let hash2 = run(PortableHashAlgorithm::Hash2, &events, events.len());
        let legacy = run(PortableHashAlgorithm::Legacy, &events, events.len());
        for slice in 1..=5 {
            assert_eq!(run(PortableHashAlgorithm::Hash2, &events, slice), hash2);
            assert_eq!(run(PortableHashAlgorithm::Legacy, &events, slice), legacy);
        }
        // OTP 29: phash2(T, 1 bsl 32) and the zero-based make_hash word
        // immediately below phash(T, 1 bsl 32).
        assert_eq!(hash2, 1_470_753_821);
        assert_eq!(legacy, 997_970_690);
        assert_eq!(hash2, make_hash2(&OracleSource).unwrap().hash);
        assert_eq!(legacy, make_hash(&OracleSource).unwrap());
    }

    #[test]
    fn streamed_bignums_match_value_normalized_whole_calls() {
        let cases = [
            (false, vec![]),
            (true, vec![0; 8]),
            (false, 42_u64.to_le_bytes().to_vec()),
            (true, 42_u64.to_le_bytes().to_vec()),
            (false, (1_u64 << 60).to_le_bytes().to_vec()),
            (true, (1_u64 << 60).to_le_bytes().to_vec()),
            (
                false,
                [7_u64, 0, 3]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect(),
            ),
            (
                true,
                [7_u64, 3, 0]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect(),
            ),
        ];
        for (negative, bytes) in cases {
            let limbs = bytes
                .chunks(8)
                .map(|chunk| {
                    let mut value = [0; 8];
                    value[..chunk.len()].copy_from_slice(chunk);
                    u64::from_le_bytes(value)
                })
                .collect::<Vec<_>>();
            let mut events = Vec::with_capacity(limbs.len() + 2);
            events.push(PortableHashEvent::BeginBigInteger {
                negative,
                limb_count: limbs.len(),
            });
            events.extend(limbs.iter().copied().map(PortableHashEvent::BigIntegerLimb));
            events.push(PortableHashEvent::EndBigInteger);
            let source = BigSource { negative, bytes };
            assert_eq!(
                run(PortableHashAlgorithm::Hash2, &events, 1),
                make_hash2(&source).unwrap().hash
            );
            assert_eq!(
                run(PortableHashAlgorithm::Legacy, &events, 1),
                make_hash(&source).unwrap()
            );
        }
    }

    struct BigListHeadSource {
        negative: bool,
        bytes: Vec<u8>,
    }

    impl<'a> TermSource<'a> for BigListHeadSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            Ok(match node {
                0 => TermView::Cons { head: 1, tail: 2 },
                1 => TermView::Integer(1),
                2 => TermView::Cons { head: 3, tail: 6 },
                3 => TermView::BigInteger(BigInteger {
                    negative: self.negative,
                    magnitude_le: Cow::Borrowed(&self.bytes),
                }),
                6 => TermView::Nil,
                _ => return Err(invalid("unknown list-head bignum node")),
            })
        }
    }

    #[test]
    fn streamed_bignum_list_heads_match_direct_normalized_terms() {
        // The deferred list-head bignum path: byte-eligible heads join the
        // cons byte pack, everything else folds the pending pack exactly
        // once. Compare both engines against direct hashing of [1, Big],
        // whose leading integer keeps a nonempty pack open at the head.
        let cases = [
            (false, vec![]),
            (true, vec![0_u8; 8]),
            (false, 42_u64.to_le_bytes().to_vec()),
            (true, 42_u64.to_le_bytes().to_vec()),
            (false, 300_u64.to_le_bytes().to_vec()),
            (
                false,
                [7_u64, 0, 3]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect(),
            ),
            (
                true,
                [7_u64, 3, 0]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect(),
            ),
        ];
        for (negative, bytes) in cases {
            let limbs = bytes
                .chunks(8)
                .map(|chunk| {
                    let mut value = [0; 8];
                    value[..chunk.len()].copy_from_slice(chunk);
                    u64::from_le_bytes(value)
                })
                .collect::<Vec<_>>();
            let mut events = vec![
                PortableHashEvent::BeginCons,
                PortableHashEvent::Integer(1),
                PortableHashEvent::BeginCons,
                PortableHashEvent::BeginBigInteger {
                    negative,
                    limb_count: limbs.len(),
                },
            ];
            events.extend(limbs.iter().copied().map(PortableHashEvent::BigIntegerLimb));
            events.push(PortableHashEvent::EndBigInteger);
            events.push(PortableHashEvent::Nil);
            events.push(PortableHashEvent::End);
            events.push(PortableHashEvent::End);

            let source = BigListHeadSource {
                negative,
                bytes: bytes.clone(),
            };
            assert_eq!(
                run(PortableHashAlgorithm::Hash2, &events, 1),
                make_hash2(&source).unwrap().hash,
                "hash2 list-head bignum {negative} {bytes:?}"
            );
            assert_eq!(
                run(PortableHashAlgorithm::Legacy, &events, 1),
                make_hash(&source).unwrap(),
                "legacy list-head bignum {negative} {bytes:?}"
            );
        }
    }

    #[test]
    fn native_record_values_require_atom_table_index_order() {
        let events = [
            PortableHashEvent::BeginNativeRecord {
                module: b"m",
                name: b"r",
                exported: true,
                field_count: 2,
            },
            PortableHashEvent::NativeRecordField {
                name: b"hash_probe_late",
            },
            PortableHashEvent::NativeRecordField {
                name: b"hash_probe_early",
            },
            PortableHashEvent::NativeRecordValue {
                atom_table_index: 2,
            },
            PortableHashEvent::Integer(22),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: 9,
            },
            PortableHashEvent::Integer(99),
            PortableHashEvent::End,
        ];
        assert_eq!(
            run(PortableHashAlgorithm::Hash2, &events, 1),
            make_hash2(&NativeRecordSource).unwrap().hash
        );

        let mut malformed = PortableHashStream::new(PortableHashAlgorithm::Hash2);
        malformed.try_reserve_events(events.len()).unwrap();
        for event in &events[..3] {
            malformed.accept(*event).unwrap();
        }
        // The first announcement (9) and its value are in order; the
        // second announcement (2) is out of order one accepted value into
        // a two-field record. The diagnostic reports the record's declared
        // field count, not the remaining work at the rejection point.
        malformed
            .accept(PortableHashEvent::NativeRecordValue {
                atom_table_index: 9,
            })
            .unwrap();
        malformed.accept(PortableHashEvent::Integer(99)).unwrap();
        let out_of_order = malformed.accept(PortableHashEvent::NativeRecordValue {
            atom_table_index: 2,
        });
        assert_eq!(
            out_of_order,
            Err(PortableHashEventRejection::Hash(
                HashError::NonPortableNativeRecordOrder { field_count: 2 }
            ))
        );
        // A hash rejection is terminal; later events cannot revive the
        // stream.
        assert_eq!(
            malformed.accept(PortableHashEvent::Integer(1)),
            Err(PortableHashEventRejection::Terminal)
        );
    }

    #[test]
    fn oversized_streamed_record_field_count_is_refused() {
        let mut stream = PortableHashStream::new(PortableHashAlgorithm::Hash2);
        stream.try_reserve_events(1).unwrap();
        assert_eq!(
            stream.accept(PortableHashEvent::BeginNativeRecord {
                module: b"m",
                name: b"r",
                exported: true,
                field_count: usize::MAX,
            }),
            Err(PortableHashEventRejection::Hash(invalid(
                "native-record field count exceeds the hashable arity domain"
            )))
        );
    }
    struct RepeatedNativeRecordSource;

    impl<'a> TermSource<'a> for RepeatedNativeRecordSource {
        type Node = usize;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, usize>, HashError> {
            if node == 0 {
                Ok(TermView::NativeRecord {
                    module: b"m",
                    name: b"r",
                    exported: false,
                    field_count: 4,
                    value_order: RecordValueOrder::AtomTableIndex,
                })
            } else {
                Ok(TermView::Integer([11, 22, 33, 44][node - 1]))
            }
        }

        fn record_field(&'a self, _: usize, index: usize) -> Option<RecordField<'a, usize>> {
            let (name, atom_index) = [
                (b"dream_native_record_dup_g".as_slice(), 9),
                (b"dream_native_record_dup_f".as_slice(), 2),
                (b"dream_native_record_dup_g".as_slice(), 9),
                (b"dream_native_record_dup_f".as_slice(), 2),
            ]
            .get(index)
            .copied()?;
            Some(RecordField {
                name,
                atom_table_index: Some(atom_index),
                value: index + 1,
            })
        }
    }

    #[test]
    fn repeated_native_record_occurrences_match_historical_digest() {
        // Historical digest pinned when this fixture was introduced
        // against an earlier OTP 29 build: definition [g,f,g,f], values
        // [11,22,33,44], f interned before g. The currently pinned OTP
        // decoder rejects repeated field names in RECORD_EXT outright
        // (binary_to_term fails with badarg), so this pins DREAM's own
        // source-representation behavior for repeated occurrences, not a
        // current OTP decode path.
        let expected = 3_214_062_798;
        let source = RepeatedNativeRecordSource;
        assert_eq!(make_hash2(&source).unwrap().hash, expected);
        let mut events = vec![PortableHashEvent::BeginNativeRecord {
            module: b"m",
            name: b"r",
            exported: false,
            field_count: 4,
        }];
        for name in [
            b"dream_native_record_dup_g".as_slice(),
            b"dream_native_record_dup_f".as_slice(),
            b"dream_native_record_dup_g".as_slice(),
            b"dream_native_record_dup_f".as_slice(),
        ] {
            events.push(PortableHashEvent::NativeRecordField { name });
        }
        for (atom_table_index, value) in [(2, 22), (2, 44), (9, 11), (9, 33)] {
            events.push(PortableHashEvent::NativeRecordValue { atom_table_index });
            events.push(PortableHashEvent::Integer(value));
        }
        events.push(PortableHashEvent::End);
        assert_eq!(run(PortableHashAlgorithm::Hash2, &events, 1), expected);
    }

    /// At `bit_len = 2^35 + 3` the complete-byte count wraps to zero, so
    /// the first complete byte beyond the masked extent already carries
    /// the digest tail. The declared final 3-bit chunk must still
    /// complete the stream with that masked-extent digest.
    struct MaskedTailSource;

    impl<'a> TermSource<'a> for MaskedTailSource {
        type Node = ();

        fn root(&'a self) {}

        fn view(&'a self, (): ()) -> Result<TermView<'a, ()>, HashError> {
            Ok(TermView::BitString(BitString {
                bytes: Cow::Borrowed(&[0xb4]),
                bit_len: 3,
            }))
        }
    }

    #[test]
    fn masked_extent_bitstream_accepts_the_final_partial_chunk() {
        let mut stream = PortableHashStream::new(PortableHashAlgorithm::Hash2);
        stream.try_reserve_events(4).unwrap();
        stream
            .accept(PortableHashEvent::BeginBitString {
                bit_len: (1 << 35) + 3,
            })
            .unwrap();
        // This complete byte lands beyond the wrapped (zero) block extent
        // and is captured as the digest tail.
        stream
            .accept(PortableHashEvent::BitStringChunk {
                bits: 0xb4 << 56,
                width: 8,
            })
            .unwrap();
        // Advance the declared position to just before the final chunk
        // without materialising 2^35 bits of events.
        let StreamState::Hash2(state) = &mut stream.state else {
            panic!("hash2 stream state");
        };
        let Some(Hash2Frame::BitString(bits)) = state.frames.last_mut() else {
            panic!("bitstring frame");
        };
        assert_eq!(bits.tail_value, Some(0xb4 >> 5));
        bits.seen_bits = 1 << 35;

        // The declared final partial chunk completes the stream instead of
        // colliding with the captured tail.
        stream
            .accept(PortableHashEvent::BitStringChunk {
                bits: 0b101 << 61,
                width: 3,
            })
            .unwrap();
        stream.accept(PortableHashEvent::EndBitString).unwrap();
        let streamed = stream.finish().unwrap();

        // The digest matches the direct path's masked-extent selection:
        // block hash over zero bytes, then the tail bits of byte 0xb4.
        assert_eq!(streamed, make_hash2(&MaskedTailSource).unwrap().hash);
    }
}
