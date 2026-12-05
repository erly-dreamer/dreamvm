//! Representation-neutral OTP-compatible portable term hashing.
//!
//! [`make_hash2`] implements the 32-bit core behind
//! `erlang:phash2/1,2`; [`make_hash`] implements the distinct legacy core
//! behind `erlang:phash/2`. Concrete term representations implement the
//! borrowed [`TermSource`] adapter instead of converting their graph into an
//! owned interchange type.
//!
//! The hash functions match OTP 29 observable `erlang:phash2/1,2` and
//! legacy `erlang:phash/2` outputs over the portable term domain. Native
//! records are the one family callers must plan for: hashing a
//! multi-field record requires the source's VM atom-table order
//! ([`RecordValueOrder`]; empty and single-field records accept
//! definition order), and the streaming legacy core refuses
//! native-record events it walks itself ([`HashError::LegacyNativeRecord`]). The underlying 32-bit
//! block-mixing primitive (`mix` / [`block_hash`]) implements Bob
//! Jenkins's 1996 public-domain `lookup2` algorithm. Compound values are
//! walked with explicit work stacks, so term depth consumes heap space
//! rather than the Rust call stack.

use alloc::borrow::Cow;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

mod streaming;

pub use streaming::{
    PortableHashAlgorithm, PortableHashCapacityRejection, PortableHashEvent,
    PortableHashEventRejection, PortableHashStream,
};

/// A value-normalized arbitrary-precision integer.
///
/// `magnitude_le` is the absolute value in little-endian base-256. Leading
/// zero bytes are accepted and ignored by the core. A negative zero is
/// normalized to integer zero.
#[derive(Debug, Clone)]
pub struct BigInteger<'a> {
    /// Whether the mathematical value is negative.
    pub negative: bool,
    /// Absolute-value bytes, least-significant byte first.
    pub magnitude_le: Cow<'a, [u8]>,
}

/// A canonical bitstring view.
///
/// Bits are MSB-first within each byte, matching ETF and OTP heap bitstrings.
/// `bit_len` may end within the final byte; unused low bits are ignored.
#[derive(Debug, Clone)]
pub struct BitString<'a> {
    /// Canonical bytes beginning at bit offset zero.
    pub bytes: Cow<'a, [u8]>,
    /// Number of significant bits.
    pub bit_len: usize,
}

/// The information an adapter has about native-record value storage order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordValueOrder {
    /// Values are already in definition order.
    ///
    /// This is sufficient only for empty and single-field records because OTP
    /// reorders larger instances by atom-table index.
    Definition,
    /// The adapter provides VM atom indexes and definition-order occurrences.
    AtomTableIndex,
    /// The source representation does not preserve OTP's value order.
    Unavailable,
}

/// One field of a native record.
#[derive(Debug, Clone, Copy)]
pub struct RecordField<'a, N> {
    /// Field-name atom bytes.
    pub name: &'a [u8],
    /// VM atom-table index, when preserved by the source.
    pub atom_table_index: Option<u32>,
    /// Field value node.
    pub value: N,
}

/// A borrowed structural projection of one BEAM term node.
///
/// Compound child nodes are obtained through [`TermSource`]'s indexed
/// accessors. Keeping the projection small avoids allocating a temporary
/// child vector for tuples, maps, funs, or native records.
#[derive(Debug, Clone)]
pub enum TermView<'a, N> {
    /// An integer carried in a signed machine word.
    Integer(i64),
    /// An arbitrary-precision integer.
    BigInteger(BigInteger<'a>),
    /// An IEEE-754 double.
    Float(f64),
    /// An atom's UTF-8 name bytes.
    Atom(&'a [u8]),
    /// The empty list.
    Nil,
    /// A process identifier; the portable hash folds only the numeric id.
    Pid(u32),
    /// A port identifier; the portable hash folds the full 64-bit id.
    Port(u64),
    /// A reference; the portable hash folds only the first id word.
    Reference(u32),
    /// A tuple with the supplied arity.
    Tuple {
        /// Number of elements.
        arity: usize,
    },
    /// One list cell.
    Cons {
        /// Head node.
        head: N,
        /// Tail node.
        tail: N,
    },
    /// A map with the supplied pair count.
    Map {
        /// Number of key/value pairs.
        size: usize,
    },
    /// A byte-aligned binary.
    Binary(&'a [u8]),
    /// A possibly sub-byte bitstring.
    BitString(BitString<'a>),
    /// A local fun and its captured environment.
    LocalFun {
        /// Defining module atom bytes.
        module: &'a [u8],
        /// Function-table index.
        index: u32,
        /// Legacy uniqueness word.
        old_uniq: u32,
        /// Number of captured terms.
        env_len: usize,
    },
    /// An external `fun M:F/A`.
    ExternalFun {
        /// Module atom bytes.
        module: &'a [u8],
        /// Function atom bytes.
        function: &'a [u8],
        /// Arity.
        arity: u32,
    },
    /// An OTP 29 native-record instance.
    NativeRecord {
        /// Defining module atom bytes.
        module: &'a [u8],
        /// Record-name atom bytes.
        name: &'a [u8],
        /// Whether the definition is exported.
        exported: bool,
        /// Number of fields.
        field_count: usize,
        /// Information available about instance value order.
        value_order: RecordValueOrder,
    },
}

/// Typed failures from portable hashing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashError {
    /// A concrete runtime exposed an additive or internal non-BEAM value.
    UnsupportedTerm {
        /// Stable human-readable term-family name.
        kind: &'static str,
    },
    /// A multi-field `RECORD_EXT` lacks OTP's VM-local atom-index order.
    NonPortableNativeRecordOrder {
        /// Number of fields whose value order cannot be reconstructed.
        field_count: usize,
    },
    /// The legacy streaming hasher does not accept native record events it
    /// walks itself; records reached under a map are hashed by the nested
    /// Hash2 authority instead.
    LegacyNativeRecord,
    /// A `TermSource` returned a compound shape without the promised child.
    InvalidSource {
        /// Adapter contract that was violated.
        detail: &'static str,
    },
}

impl fmt::Display for HashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedTerm { kind } => {
                write!(f, "term family `{kind}` has no OTP portable hash")
            }
            Self::NonPortableNativeRecordOrder { field_count } => write!(
                f,
                "the {field_count}-field native record does not preserve OTP atom-table value order"
            ),
            Self::LegacyNativeRecord => {
                f.write_str("legacy streaming phash does not accept native record events")
            }
            Self::InvalidSource { detail } => {
                write!(f, "term-source adapter invariant violated: {detail}")
            }
        }
    }
}

impl core::error::Error for HashError {}

/// Full hash result plus the amount of term-graph work performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashOutcome {
    /// Full 32-bit OTP hash word.
    pub hash: u32,
    /// Saturating count of term nodes visited.
    pub nodes: u32,
}

/// Borrowed adapter from a concrete term graph to the portable hash core.
///
/// The associated [`Node`](TermSource::Node) should be a small `Copy` handle,
/// normally a reference or a reference-plus-index cursor. The hash engine
/// stores these handles on its explicit work stack and never clones the
/// source's term graph. It re-projects nodes during traversal and follows
/// list tails until a terminal shape, so implementors must expose a
/// finite, stable graph: the same node projects to the same view for the
/// duration of one hash call, and every chain of child handles terminates.
pub trait TermSource<'a> {
    /// A borrowed handle to one term node.
    type Node: Copy;

    /// Return the graph's root node.
    fn root(&'a self) -> Self::Node;

    /// Project one node into its immediate or compound shape.
    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError>;

    /// Return tuple element `index`.
    fn tuple_element(&'a self, _node: Self::Node, _index: usize) -> Option<Self::Node> {
        None
    }

    /// Return map pair `index`.
    fn map_pair(&'a self, _node: Self::Node, _index: usize) -> Option<(Self::Node, Self::Node)> {
        None
    }

    /// Visit every map pair exactly once.
    ///
    /// The default uses [`map_pair`](Self::map_pair) in reverse index order,
    /// preserving the hash core's stack schedule for vector-backed adapters.
    /// Representations without efficient indexed access, such as a HAMT, may
    /// override this method and stream their borrowed iterator instead. Pair
    /// order does not affect OTP's xor-folded map hash.
    ///
    /// The projection must supply canonical, unique keys: this fold counts
    /// visits, not identities, so duplicated keys silently hash the
    /// duplicated pairs. Decoders and wire adapters validate key uniqueness
    /// where the map is built; this core trusts the validated projection.
    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        for index in (0..size).rev() {
            let (key, value) = self.map_pair(node, index).ok_or(HashError::InvalidSource {
                detail: "map pair missing",
            })?;
            visit(key, value);
        }
        Ok(())
    }

    /// Return local-fun environment element `index`.
    fn fun_environment(&'a self, _node: Self::Node, _index: usize) -> Option<Self::Node> {
        None
    }

    /// Return native-record field `index` in definition order.
    fn record_field(
        &'a self,
        _node: Self::Node,
        _index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        None
    }
}

const HCONST: u32 = 0x9e37_79b9;
const HCONST_2: u32 = 0x3c6e_f372;
const HCONST_3: u32 = 0xdaa6_6d2b;
const HCONST_4: u32 = 0x78dd_e6e4;
const HCONST_5: u32 = 0x1715_609d;
const HCONST_6: u32 = 0xb54c_da56;
const HCONST_7: u32 = 0x5384_540f;
const HCONST_9: u32 = 0x8ff3_4781;
const HCONST_10: u32 = 0x2e2a_c13a;
const HCONST_11: u32 = 0xcc62_3af3;
const HCONST_12: u32 = 0x6a99_b4ac;
const HCONST_13: u32 = 0x08d1_2e65;
const HCONST_14: u32 = 0xa708_a81e;
const HCONST_15: u32 = 0x4540_21d7;
const HCONST_16: u32 = 0xe377_9b90;
const HCONST_19: u32 = 0xbe1e_08bb;
const HCONST_23: u32 = HCONST.wrapping_mul(23);
const NIL_SEED: u32 = 3_468_870_702;
const NIL_DEF: u32 = 0x02;
const MAX_SMALL: i64 = (1i64 << 59) - 1;
const MIN_SMALL: i64 = -(1i64 << 59);

#[inline]
#[allow(clippy::many_single_char_names)]
fn mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 13;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 8;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 13;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 12;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 16;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 5;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 3;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 10;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 15;
    (a, b, c)
}

struct Hash2Accumulator {
    hash: u32,
}

impl Hash2Accumulator {
    fn new() -> Self {
        Self { hash: 0 }
    }

    #[inline]
    fn uint32_hash_2(&mut self, e1: u32, e2: u32, aconst: u32) {
        let a = aconst.wrapping_add(e1);
        let b = aconst.wrapping_add(e2);
        let (_, _, c) = mix(a, b, self.hash);
        self.hash = c;
    }

    #[inline]
    fn uint32_hash(&mut self, value: u32, aconst: u32) {
        self.uint32_hash_2(value, 0, aconst);
    }

    #[inline]
    fn sint32_hash(&mut self, value: i32, aconst: u32) {
        if value < 0 {
            self.uint32_hash((value as i64).unsigned_abs() as u32, aconst);
        }
        self.uint32_hash(value as u32, aconst);
    }
}

/// Textbook PJW / ELF hash over atom bytes, matching OTP 29 observable
/// `erts/emulator/beam/atom.c::atom_hash`.
///
/// This is public for adapters that cache the same source-derived atom word;
/// normal callers use [`make_hash2`] or [`make_hash`].
pub fn atom_hash(name: &[u8]) -> u32 {
    let mut hash = 0u32;
    let mut index = 0;
    while index < name.len() {
        let mut value = u32::from(name[index]);
        if index + 1 < name.len() && (value & 0xfe) == 0xc2 && (name[index + 1] & 0xc0) == 0x80 {
            value = ((value << 6) | (u32::from(name[index + 1]) & 0x3f)) & 0xff;
            index += 2;
        } else {
            index += 1;
        }
        hash = (hash << 4).wrapping_add(value);
        let high = hash & 0xf000_0000;
        if high != 0 {
            hash ^= high >> 24;
            hash ^= high;
        }
    }
    hash
}

const BLOCK_HASH_BYTES_PER_ITER: usize = 12;

/// Incremental Bob Jenkins (1996, public-domain) `lookup2` block hasher
/// matching OTP's `block_hash` and `erts_iov_block_hash` observable digests.
///
/// Full 12-byte blocks are loaded directly as three little-endian `u32` words
/// without per-byte staging; only sub-12-byte chunk remainders touch the
/// internal stack buffer. Used internally for binary and bitstring portable
/// hashing (list elements fold through their own packed-byte loops) and
/// externally by `LOCAL_EXT` (`tag 121`) wire frames.
#[derive(Debug, Clone, Copy)]
pub struct SelectedBlockHash {
    total_len: usize,
    /// Bytes still expected; `None` once a push overran the budget. A
    /// saturated count can never be mistaken for exact completion.
    remaining: Option<usize>,
    a: u32,
    b: u32,
    c: u32,
    buffer: [u8; BLOCK_HASH_BYTES_PER_ITER],
    buffered: usize,
}

#[inline]
fn mix_block_12(a: &mut u32, b: &mut u32, c: &mut u32, chunk: &[u8; BLOCK_HASH_BYTES_PER_ITER]) {
    *a = a.wrapping_add(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    *b = b.wrapping_add(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
    *c = c.wrapping_add(u32::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11],
    ]));
    (*a, *b, *c) = mix(*a, *b, *c);
}

impl SelectedBlockHash {
    /// Create a block hasher seeded with `seed` expecting `total_len` bytes.
    #[must_use]
    #[inline]
    pub const fn new(seed: u32, total_len: usize) -> Self {
        Self {
            total_len,
            remaining: Some(total_len),
            a: HCONST,
            b: HCONST,
            c: seed,
            buffer: [0; BLOCK_HASH_BYTES_PER_ITER],
            buffered: 0,
        }
    }

    /// Feed a contiguous slice of bytes into the lookup2 state.
    ///
    /// Pushing more than the remaining byte budget marks the stream
    /// over-run; `finish` then refuses instead of matching a saturated
    /// count against the expected length.
    #[inline]
    pub fn push(&mut self, mut bytes: &[u8]) {
        self.remaining = self
            .remaining
            .and_then(|remaining| remaining.checked_sub(bytes.len()));
        if self.buffered > 0 {
            let need = BLOCK_HASH_BYTES_PER_ITER - self.buffered;
            if bytes.len() < need {
                self.buffer[self.buffered..self.buffered + bytes.len()].copy_from_slice(bytes);
                self.buffered += bytes.len();
                return;
            }
            let (head, rest) = bytes.split_at(need);
            self.buffer[self.buffered..BLOCK_HASH_BYTES_PER_ITER].copy_from_slice(head);
            mix_block_12(&mut self.a, &mut self.b, &mut self.c, &self.buffer);
            self.buffered = 0;
            bytes = rest;
        }

        let (chunks, rem) = bytes.as_chunks::<BLOCK_HASH_BYTES_PER_ITER>();
        for chunk in chunks {
            mix_block_12(&mut self.a, &mut self.b, &mut self.c, chunk);
        }
        if !rem.is_empty() {
            self.buffer[..rem.len()].copy_from_slice(rem);
            self.buffered = rem.len();
        }
    }

    /// Finalize an unsplit byte stream, returning `None` if the number of
    /// pushed bytes differs from `total_len`.
    #[must_use]
    #[inline]
    pub fn finish(self) -> Option<u32> {
        self.finish_with_last_iov_segment_len(None)
    }

    /// Finalize with OTP's `erts_iov_block_hash` multi-iovec tail rule.
    ///
    /// In `erl_term_hashing.c::erts_iov_block_hash`, a final partial 12-byte
    /// block assembled across multiple iovec fragments passes only the last
    /// copied fragment's length to `block_hash_final_bytes`, while `total_len`
    /// still folds every byte into `c`. Passing `None` uses the ordinary flat
    /// remainder length. Returns `None` if pushed bytes differ from `total_len`.
    #[must_use]
    #[inline]
    pub fn finish_with_last_iov_segment_len(
        mut self,
        last_iov_segment_len: Option<usize>,
    ) -> Option<u32> {
        if self.remaining != Some(0) {
            return None;
        }
        self.c = self.c.wrapping_add(self.total_len as u32);
        let tail_len = last_iov_segment_len.map_or(self.buffered, |seg| seg.min(self.buffered));
        let tail = &self.buffer[..tail_len];
        if tail.len() >= 11 {
            self.c = self.c.wrapping_add(u32::from(tail[10]) << 24);
        }
        if tail.len() >= 10 {
            self.c = self.c.wrapping_add(u32::from(tail[9]) << 16);
        }
        if tail.len() >= 9 {
            self.c = self.c.wrapping_add(u32::from(tail[8]) << 8);
        }
        if tail.len() >= 8 {
            self.b = self.b.wrapping_add(u32::from(tail[7]) << 24);
        }
        if tail.len() >= 7 {
            self.b = self.b.wrapping_add(u32::from(tail[6]) << 16);
        }
        if tail.len() >= 6 {
            self.b = self.b.wrapping_add(u32::from(tail[5]) << 8);
        }
        if tail.len() >= 5 {
            self.b = self.b.wrapping_add(u32::from(tail[4]));
        }
        if tail.len() >= 4 {
            self.a = self.a.wrapping_add(u32::from(tail[3]) << 24);
        }
        if tail.len() >= 3 {
            self.a = self.a.wrapping_add(u32::from(tail[2]) << 16);
        }
        if tail.len() >= 2 {
            self.a = self.a.wrapping_add(u32::from(tail[1]) << 8);
        }
        if let Some(&first) = tail.first() {
            self.a = self.a.wrapping_add(u32::from(first));
        }
        Some(mix(self.a, self.b, self.c).2)
    }
}

/// Compute OTP's lookup2 `block_hash` over a contiguous byte slice.
#[must_use]
#[inline]
pub fn block_hash(block: &[u8], initval: u32) -> u32 {
    let mut hasher = SelectedBlockHash::new(initval, block.len());
    hasher.push(block);
    hasher
        .finish()
        .expect("single-slice push matches declared total_len")
}

fn is_otp_small(value: i64) -> bool {
    (MIN_SMALL..=MAX_SMALL).contains(&value)
}

fn is_ssmall28(value: i64) -> bool {
    ((value >> 27).wrapping_add(1) as u64) < 2
}

fn hash_small_integer(hash: &mut Hash2Accumulator, value: i64) {
    if is_ssmall28(value) {
        hash.sint32_hash(value as i32, HCONST);
    } else {
        let (constant, magnitude) = if value < 0 {
            (HCONST_10, value.unsigned_abs())
        } else {
            (HCONST_11, value as u64)
        };
        hash.uint32_hash_2(magnitude as u32, (magnitude >> 32) as u32, constant);
    }
}

fn normalized_magnitude(bytes: &[u8]) -> &[u8] {
    let len = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |index| index + 1);
    &bytes[..len]
}

fn magnitude_as_small(bytes: &[u8], negative: bool) -> Option<i64> {
    let bytes = normalized_magnitude(bytes);
    if bytes.len() > 8 {
        return None;
    }
    let mut magnitude = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        magnitude |= u64::from(*byte) << (index * 8);
    }
    if negative {
        if magnitude > (1u64 << 59) {
            return None;
        }
        Some(-(magnitude as i64))
    } else if magnitude <= MAX_SMALL as u64 {
        Some(magnitude as i64)
    } else {
        None
    }
}

fn hash_big_integer(hash: &mut Hash2Accumulator, integer: &BigInteger<'_>) {
    let bytes = normalized_magnitude(&integer.magnitude_le);
    let constant = if integer.negative {
        HCONST_10
    } else {
        HCONST_11
    };
    if bytes.is_empty() {
        hash.uint32_hash_2(0, 0, constant);
        return;
    }
    for chunk in bytes.chunks(8) {
        let mut digit = 0u64;
        for (index, byte) in chunk.iter().enumerate() {
            digit |= u64::from(*byte) << (index * 8);
        }
        hash.uint32_hash_2(digit as u32, (digit >> 32) as u32, constant);
    }
}

fn hash_float(hash: &mut Hash2Accumulator, value: f64) {
    let value = if value == 0.0 { 0.0 } else { value };
    let bits = value.to_bits();
    hash.uint32_hash_2((bits >> 32) as u32, bits as u32, HCONST_12);
}

fn hash_atom(hash: &mut Hash2Accumulator, name: &[u8]) {
    let value = atom_hash(name);
    if hash.hash == 0 {
        hash.hash = value;
    } else {
        hash.uint32_hash(value, HCONST_3);
    }
}

enum Hash2Work<N> {
    Term(N),
    MapPair,
    MapTail { saved_hash: u32, saved_xor: u32 },
}

/// Compute the full 32-bit OTP `make_hash2` word.
pub fn make_hash2<'a, S>(source: &'a S) -> Result<HashOutcome, HashError>
where
    S: TermSource<'a>,
{
    make_hash2_node(source, source.root())
}

/// Compute `erlang:phash2/1`, the low 27 bits of [`make_hash2`].
pub fn phash2<'a, S>(source: &'a S) -> Result<u32, HashError>
where
    S: TermSource<'a>,
{
    Ok(make_hash2(source)?.hash & ((1u32 << 27) - 1))
}

/// Compute `erlang:phash2/2` for a caller-supplied range.
///
/// Returns `Ok(None)` when `range` is outside `1..=2^32`. The `2^32`
/// special case returns the unreduced full hash.
pub fn phash2_range<'a, S>(source: &'a S, range: u64) -> Result<Option<u32>, HashError>
where
    S: TermSource<'a>,
{
    if range == 0 || range > (1u64 << 32) {
        return Ok(None);
    }
    let hash = u64::from(make_hash2(source)?.hash);
    Ok(Some(if range == (1u64 << 32) {
        hash as u32
    } else {
        (hash % range) as u32
    }))
}

fn make_hash2_node<'a, S>(source: &'a S, root: S::Node) -> Result<HashOutcome, HashError>
where
    S: TermSource<'a>,
{
    let mut hash = Hash2Accumulator::new();
    let mut xor_pairs = 0u32;
    let mut stack = Vec::new();
    let mut current = Some(root);
    let mut nodes = 0u32;

    loop {
        if let Some(node) = current.take() {
            nodes = nodes.saturating_add(1);
            hash2_one(
                source,
                &mut hash,
                &mut xor_pairs,
                &mut stack,
                &mut nodes,
                node,
            )?;
        }

        loop {
            match stack.pop() {
                None => {
                    return Ok(HashOutcome {
                        hash: hash.hash,
                        nodes,
                    });
                }
                Some(Hash2Work::Term(node)) => {
                    current = Some(node);
                    break;
                }
                Some(Hash2Work::MapPair) => {
                    xor_pairs ^= hash.hash;
                    hash.hash = 0;
                }
                Some(Hash2Work::MapTail {
                    saved_hash,
                    saved_xor,
                }) => {
                    hash.hash = saved_hash;
                    hash.uint32_hash(xor_pairs, HCONST_19);
                    xor_pairs = saved_xor;
                }
            }
        }
    }
}

fn invalid(detail: &'static str) -> HashError {
    HashError::InvalidSource { detail }
}

fn hash2_one<'a, S>(
    source: &'a S,
    hash: &mut Hash2Accumulator,
    xor_pairs: &mut u32,
    stack: &mut Vec<Hash2Work<S::Node>>,
    nodes: &mut u32,
    node: S::Node,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    match source.view(node)? {
        TermView::Integer(value) => {
            if is_otp_small(value) {
                hash_small_integer(hash, value);
            } else {
                let magnitude = value.unsigned_abs().to_le_bytes();
                let integer = BigInteger {
                    negative: value < 0,
                    magnitude_le: Cow::Borrowed(magnitude.as_slice()),
                };
                hash_big_integer(hash, &integer);
            }
        }
        TermView::BigInteger(integer) => {
            if let Some(value) = magnitude_as_small(&integer.magnitude_le, integer.negative) {
                hash_small_integer(hash, value);
            } else {
                hash_big_integer(hash, &integer);
            }
        }
        TermView::Float(value) => hash_float(hash, value),
        TermView::Atom(name) => hash_atom(hash, name),
        TermView::Nil => {
            if hash.hash == 0 {
                hash.hash = NIL_SEED;
            } else {
                hash.uint32_hash(NIL_DEF, HCONST_2);
            }
        }
        TermView::Pid(number) => hash.uint32_hash(number, HCONST_5),
        TermView::Port(number) => {
            hash.uint32_hash_2(number as u32, (number >> 32) as u32, HCONST_6);
        }
        TermView::Reference(first) => hash.uint32_hash(first, HCONST_7),
        TermView::Tuple { arity } => {
            hash.uint32_hash(arity as u32, HCONST_9);
            for index in (0..arity).rev() {
                let child = source
                    .tuple_element(node, index)
                    .ok_or_else(|| invalid("tuple element missing"))?;
                stack.push(Hash2Work::Term(child));
            }
        }
        TermView::Cons { .. } => {
            hash2_list(source, hash, stack, nodes, node)?;
        }
        TermView::Map { size } => {
            hash.uint32_hash(size as u32, HCONST_16);
            if size == 0 {
                return Ok(());
            }
            stack.push(Hash2Work::MapTail {
                saved_hash: hash.hash,
                saved_xor: *xor_pairs,
            });
            hash.hash = 0;
            *xor_pairs = 0;
            let mut pair_count = 0usize;
            source.for_each_map_pair(node, size, |key, value| {
                pair_count = pair_count.saturating_add(1);
                stack.push(Hash2Work::MapPair);
                stack.push(Hash2Work::Term(value));
                stack.push(Hash2Work::Term(key));
            })?;
            if pair_count != size {
                return Err(invalid("map pair count differs from map size"));
            }
        }
        TermView::Binary(bytes) => hash2_bitstring(
            hash,
            &BitString {
                bytes: Cow::Borrowed(bytes),
                bit_len: bytes.len().saturating_mul(8),
            },
        )?,
        TermView::BitString(bits) => hash2_bitstring(hash, &bits)?,
        TermView::LocalFun {
            module,
            index,
            old_uniq,
            env_len,
        } => {
            hash.uint32_hash_2(env_len as u32, atom_hash(module), HCONST);
            hash.uint32_hash_2(index, old_uniq, HCONST);
            for env_index in (0..env_len).rev() {
                let child = source
                    .fun_environment(node, env_index)
                    .ok_or_else(|| invalid("fun environment element missing"))?;
                stack.push(Hash2Work::Term(child));
            }
        }
        TermView::ExternalFun {
            module,
            function,
            arity,
        } => {
            hash.uint32_hash_2(arity, atom_hash(module), HCONST);
            hash.uint32_hash(atom_hash(function), HCONST_14);
        }
        TermView::NativeRecord {
            module,
            name,
            exported,
            field_count,
            value_order,
        } => {
            hash2_native_record(
                source,
                hash,
                stack,
                nodes,
                node,
                module,
                name,
                exported,
                field_count,
                value_order,
            )?;
        }
    }
    Ok(())
}

fn hash2_bitstring(hash: &mut Hash2Accumulator, bits: &BitString<'_>) -> Result<(), HashError> {
    if bits.bit_len > bits.bytes.len().saturating_mul(8) {
        return Err(invalid("bit length exceeds supplied bytes"));
    }
    // `make_hash2_helper` deliberately truncates the complete-byte count to
    // 32 bits on 64-bit hosts for compatibility with older OTP releases.
    let full_len = (bits.bit_len / 8) & 0xffff_ffff;
    let tail_bits = bits.bit_len % 8;
    let constant = HCONST_13.wrapping_add(hash.hash);
    if full_len == 0 && tail_bits == 0 {
        hash.hash = constant;
        return Ok(());
    }
    hash.hash = block_hash(&bits.bytes[..full_len], constant);
    if tail_bits != 0 {
        let last = bits.bytes[full_len] >> (8 - tail_bits);
        hash.uint32_hash_2(tail_bits as u32, u32::from(last), HCONST_15);
    }
    Ok(())
}

fn node_as_byte<'a, S>(source: &'a S, node: S::Node) -> Result<Option<u8>, HashError>
where
    S: TermSource<'a>,
{
    Ok(match source.view(node)? {
        TermView::Integer(value) if (0..=255).contains(&value) => Some(value as u8),
        TermView::BigInteger(integer) => {
            magnitude_as_small(&integer.magnitude_le, integer.negative)
                .filter(|value| (0..=255).contains(value))
                .map(|value| value as u8)
        }
        _ => None,
    })
}

fn hash2_list<'a, S>(
    source: &'a S,
    hash: &mut Hash2Accumulator,
    stack: &mut Vec<Hash2Work<S::Node>>,
    nodes: &mut u32,
    first: S::Node,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    let mut packed = 0u32;
    let mut count = 0u32;
    let mut current = first;
    let mut is_first = true;

    loop {
        let TermView::Cons { head, tail } = source.view(current)? else {
            if count > 0 {
                hash.uint32_hash(packed, HCONST_4);
            }
            stack.push(Hash2Work::Term(current));
            return Ok(());
        };
        if !is_first {
            *nodes = nodes.saturating_add(1);
        }
        is_first = false;

        if let Some(byte) = node_as_byte(source, head)? {
            packed = (packed << 8).wrapping_add(u32::from(byte));
            if count == 3 {
                hash.uint32_hash(packed, HCONST_4);
                count = 0;
                packed = 0;
            } else {
                count += 1;
            }
            // The loop head re-projects the tail once, on the next
            // iteration: one view per cell and one for the terminal.
            current = tail;
            continue;
        }

        if count > 0 {
            hash.uint32_hash(packed, HCONST_4);
        }
        stack.push(Hash2Work::Term(tail));
        stack.push(Hash2Work::Term(head));
        return Ok(());
    }
}

/// Validate a native record's field count against the `u32` words OTP
/// folds for it: the definition arity (`count + 3`), the post-field count
/// (`count + 5`), and the record-frame arity (`count + 1`). A count
/// outside that domain cannot be hashed faithfully.
fn hashable_record_field_count(field_count: usize) -> Result<u32, HashError> {
    u32::try_from(field_count)
        .ok()
        .filter(|count| *count <= u32::MAX - 5)
        .ok_or_else(|| invalid("native-record field count exceeds the hashable arity domain"))
}

#[allow(clippy::too_many_arguments)]
fn hash2_native_record<'a, S>(
    source: &'a S,
    hash: &mut Hash2Accumulator,
    stack: &mut Vec<Hash2Work<S::Node>>,
    nodes: &mut u32,
    node: S::Node,
    module: &[u8],
    name: &[u8],
    exported: bool,
    field_count: usize,
    value_order: RecordValueOrder,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    // Resolve OTP's value-order requirement before touching field storage:
    // the ordering refusal takes precedence over per-field projection
    // errors from a source with inconsistent metadata.
    match value_order {
        RecordValueOrder::AtomTableIndex => {}
        RecordValueOrder::Definition if field_count <= 1 => {}
        RecordValueOrder::Definition | RecordValueOrder::Unavailable => {
            return Err(HashError::NonPortableNativeRecordOrder { field_count });
        }
    }

    let field_count = hashable_record_field_count(field_count)?;
    let mut definition = hash2_record_definition_prefix(
        module,
        name,
        exported,
        // The definition tuple carries the module, name, export flag, and
        // the field-name tuple: field_count + 3 elements.
        field_count + 3,
    );

    // Stage every field once as (atom index, definition ordinal, value);
    // each field name folds into the definition hash as it arrives.
    let mut fields = Vec::with_capacity(field_count as usize);
    for ordinal in 0..field_count as usize {
        let field = source
            .record_field(node, ordinal)
            .ok_or_else(|| invalid("native-record field missing"))?;
        hash_atom(&mut definition, field.name);
        let atom_index = if value_order == RecordValueOrder::AtomTableIndex {
            Some(
                field
                    .atom_table_index
                    .ok_or_else(|| invalid("native-record atom-table index missing"))?,
            )
        } else {
            None
        };
        fields.push((atom_index, ordinal, field.value));
    }
    *nodes = nodes.saturating_add(field_count + 3);
    hash.uint32_hash_2(field_count, definition.hash, HCONST_23);

    if value_order == RecordValueOrder::AtomTableIndex {
        // The external decoder admits repeated names. Preserve their
        // occurrence order instead of treating atom identity as uniqueness.
        fields.sort_unstable_by_key(|&(atom_index, ordinal, _)| (atom_index, ordinal));
    }
    for (_, _, value) in fields.into_iter().rev() {
        stack.push(Hash2Work::Term(value));
    }
    Ok(())
}

fn hash2_record_definition_prefix(
    module: &[u8],
    name: &[u8],
    exported: bool,
    definition_arity: u32,
) -> Hash2Accumulator {
    let mut definition = Hash2Accumulator::new();
    definition.uint32_hash(definition_arity, HCONST_9);
    hash_atom(&mut definition, module);
    hash_atom(&mut definition, name);
    hash_atom(&mut definition, if exported { b"true" } else { b"false" });
    definition
}

const FUNNY_NUMBER1: u32 = 268_440_163;
const FUNNY_NUMBER2: u32 = 268_439_161;
const FUNNY_NUMBER3: u32 = 268_435_459;
const FUNNY_NUMBER4: u32 = 268_436_141;
const FUNNY_NUMBER5: u32 = 268_438_633;
const FUNNY_NUMBER6: u32 = 268_437_017;
const FUNNY_NUMBER8: u32 = 268_437_511;
const FUNNY_NUMBER9: u32 = 268_439_627;
const FUNNY_NUMBER10: u32 = 268_440_479;
const FUNNY_NUMBER11: u32 = 268_440_577;
const FUNNY_NUMBER12: u32 = 268_440_581;
const FUNNY_NUMBER13: u32 = 268_440_593;
const FUNNY_NUMBER14: u32 = 268_440_611;
const FUNNY_NUMBER15: u32 = 268_440_629;

struct LegacyAccumulator {
    hash: u32,
}

impl LegacyAccumulator {
    fn new() -> Self {
        Self { hash: 0 }
    }

    fn uint32_hash_step(&mut self, value: u32, prime: u32) {
        for shift in [0, 8, 16, 24] {
            self.hash = self
                .hash
                .wrapping_mul(prime)
                .wrapping_add((value >> shift) & 0xff);
        }
    }

    fn uint32_hash_ret(&mut self, value: u32, prime1: u32, prime2: u32) {
        self.uint32_hash_step(value, prime1);
        self.hash = self.hash.wrapping_mul(prime2);
    }

    fn fold(&mut self, prime: u32, value: u32) {
        self.hash = self.hash.wrapping_mul(prime).wrapping_add(value);
    }
}

enum LegacyWork<N> {
    Term(N),
    TupleArity(u32),
    RecordArity(u32),
    CdrPre(N),
    ListPost,
}

/// Compute the full 32-bit OTP legacy `make_hash` word.
///
/// Records with multiple fields require the source's VM atom-table order.
pub fn make_hash<'a, S>(source: &'a S) -> Result<u32, HashError>
where
    S: TermSource<'a>,
{
    make_hash_node(source, source.root())
}

/// Compute `erlang:phash/2` for a caller-supplied range.
///
/// The result is one-based and may equal `2^32`. Returns `Ok(None)` when
/// `range` is outside `1..=2^32`.
pub fn phash_range<'a, S>(source: &'a S, range: u64) -> Result<Option<u64>, HashError>
where
    S: TermSource<'a>,
{
    if range == 0 || range > (1u64 << 32) {
        return Ok(None);
    }
    let hash = u64::from(make_hash(source)?);
    Ok(Some(1 + hash % range))
}

fn make_hash_node<'a, S>(source: &'a S, root: S::Node) -> Result<u32, HashError>
where
    S: TermSource<'a>,
{
    let mut hash = LegacyAccumulator::new();
    let mut stack = Vec::new();
    let mut current = Some(root);

    loop {
        if let Some(node) = current.take() {
            make_hash_one(source, &mut hash, &mut stack, node)?;
        }
        match stack.pop() {
            None => return Ok(hash.hash),
            Some(LegacyWork::Term(node)) => current = Some(node),
            Some(LegacyWork::TupleArity(arity)) => {
                hash.fold(FUNNY_NUMBER9, arity);
            }
            Some(LegacyWork::RecordArity(arity)) => {
                hash.fold(FUNNY_NUMBER15, arity);
            }
            Some(LegacyWork::CdrPre(node)) => {
                if matches!(source.view(node)?, TermView::Cons { .. }) {
                    make_hash_list(source, &mut hash, &mut stack, node)?;
                } else {
                    stack.push(LegacyWork::ListPost);
                    current = Some(node);
                }
            }
            Some(LegacyWork::ListPost) => {
                hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER8);
            }
        }
    }
}

fn make_hash_one<'a, S>(
    source: &'a S,
    hash: &mut LegacyAccumulator,
    stack: &mut Vec<LegacyWork<S::Node>>,
    node: S::Node,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    match source.view(node)? {
        TermView::Nil => {
            hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER3).wrapping_add(1);
        }
        TermView::Atom(name) => {
            hash.fold(FUNNY_NUMBER1, atom_hash(name));
        }
        TermView::Integer(value) => legacy_hash_integer(hash, value),
        TermView::BigInteger(integer) => {
            if let Some(value) = magnitude_as_small(&integer.magnitude_le, integer.negative) {
                legacy_hash_integer(hash, value);
            } else {
                legacy_hash_big_integer(hash, &integer);
            }
        }
        TermView::Float(value) => {
            let value = if value == 0.0 { 0.0 } else { value };
            let bits = value.to_bits();
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER6)
                .wrapping_add(bits as u32 ^ (bits >> 32) as u32);
        }
        TermView::Pid(number) => {
            hash.uint32_hash_ret(number, FUNNY_NUMBER5, FUNNY_NUMBER6);
        }
        TermView::Port(number) => {
            let high = (number >> 32) as u32;
            if high != 0 {
                hash.uint32_hash_step(high, FUNNY_NUMBER11);
            }
            hash.uint32_hash_ret(number as u32, FUNNY_NUMBER9, FUNNY_NUMBER10);
        }
        TermView::Reference(first) => {
            hash.uint32_hash_ret(first, FUNNY_NUMBER9, FUNNY_NUMBER10);
        }
        TermView::Tuple { arity } => {
            stack.push(LegacyWork::TupleArity(arity as u32));
            for index in (0..arity).rev() {
                let child = source
                    .tuple_element(node, index)
                    .ok_or_else(|| invalid("tuple element missing"))?;
                stack.push(LegacyWork::Term(child));
            }
        }
        TermView::Cons { .. } => make_hash_list(source, hash, stack, node)?,
        TermView::Binary(bytes) => legacy_hash_bitstring(
            hash,
            &BitString {
                bytes: Cow::Borrowed(bytes),
                bit_len: bytes.len().saturating_mul(8),
            },
        )?,
        TermView::BitString(bits) => legacy_hash_bitstring(hash, &bits)?,
        TermView::Map { .. } => {
            let hash2 = make_hash2_node(source, node)?.hash;
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER13)
                .wrapping_add(FUNNY_NUMBER14)
                .wrapping_add(hash2);
        }
        TermView::LocalFun {
            module,
            index,
            old_uniq,
            env_len,
        } => {
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER10)
                .wrapping_add(env_len as u32);
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER1)
                .wrapping_add(atom_hash(module));
            hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER2).wrapping_add(index);
            hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER2).wrapping_add(old_uniq);
            for env_index in (0..env_len).rev() {
                let child = source
                    .fun_environment(node, env_index)
                    .ok_or_else(|| invalid("fun environment element missing"))?;
                stack.push(LegacyWork::Term(child));
            }
        }
        TermView::ExternalFun {
            module,
            function,
            arity,
        } => {
            hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER11).wrapping_add(arity);
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER1)
                .wrapping_add(atom_hash(module));
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER1)
                .wrapping_add(atom_hash(function));
        }
        TermView::NativeRecord {
            module,
            name,
            exported,
            field_count,
            value_order,
        } => legacy_hash_native_record(
            source,
            hash,
            stack,
            node,
            (module, name, exported),
            field_count,
            value_order,
        )?,
    }
    Ok(())
}

fn legacy_hash_native_record<'a, S>(
    source: &'a S,
    hash: &mut LegacyAccumulator,
    stack: &mut Vec<LegacyWork<S::Node>>,
    node: S::Node,
    identity: (&[u8], &[u8], bool),
    field_count: usize,
    value_order: RecordValueOrder,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    if field_count > 1 && value_order != RecordValueOrder::AtomTableIndex {
        return Err(HashError::NonPortableNativeRecordOrder { field_count });
    }
    let (module, name, exported) = identity;
    let field_count = hashable_record_field_count(field_count)?;
    let mut definition = hash2_record_definition_prefix(module, name, exported, field_count + 3);
    let mut fields = Vec::with_capacity(field_count as usize);
    for ordinal in 0..field_count as usize {
        let field = source
            .record_field(node, ordinal)
            .ok_or_else(|| invalid("native-record field missing"))?;
        let atom_index = if value_order == RecordValueOrder::AtomTableIndex {
            field
                .atom_table_index
                .ok_or_else(|| invalid("native-record atom-table index missing"))?
        } else {
            0
        };
        hash_atom(&mut definition, field.name);
        fields.push((atom_index, ordinal, field));
    }
    fields.sort_unstable_by_key(|&(atom_index, ordinal, _)| (atom_index, ordinal));
    let mut field_order = vec![0; field_count as usize];
    for (sorted_index, &(_, ordinal, _)) in fields.iter().enumerate() {
        field_order[ordinal] = sorted_index;
    }

    // OTP's make_hash hashes the definition tuple before the sorted values.
    // Its first element maps definition positions to sorted field positions.
    for sorted_index in field_order {
        legacy_hash_integer(hash, sorted_index as i64);
    }
    hash.fold(FUNNY_NUMBER9, field_count);
    legacy_hash_integer(hash, i64::from(definition.hash));
    for atom in [module, name, if exported { b"true" } else { b"false" }] {
        hash.fold(FUNNY_NUMBER1, atom_hash(atom));
    }
    for (_, _, field) in &fields {
        hash.fold(FUNNY_NUMBER1, atom_hash(field.name));
    }
    hash.fold(FUNNY_NUMBER9, field_count + 5);
    stack.push(LegacyWork::RecordArity(field_count + 1));
    stack.extend(
        fields
            .into_iter()
            .rev()
            .map(|(_, _, field)| LegacyWork::Term(field.value)),
    );
    Ok(())
}

fn legacy_hash_integer(hash: &mut LegacyAccumulator, value: i64) {
    let magnitude = value.unsigned_abs();
    hash.uint32_hash_step(magnitude as u32, FUNNY_NUMBER2);
    if magnitude >> 32 != 0 {
        hash.uint32_hash_step((magnitude >> 32) as u32, FUNNY_NUMBER2);
    }
    hash.hash = hash.hash.wrapping_mul(if value < 0 {
        FUNNY_NUMBER4
    } else {
        FUNNY_NUMBER3
    });
}

fn legacy_hash_big_integer(hash: &mut LegacyAccumulator, integer: &BigInteger<'_>) {
    let bytes = normalized_magnitude(&integer.magnitude_le);
    if bytes.is_empty() {
        for _ in 0..4 {
            hash.hash = hash.hash.wrapping_mul(FUNNY_NUMBER2);
        }
    } else {
        let chunks = bytes.len().div_ceil(8);
        for (chunk_index, chunk) in bytes.chunks(8).enumerate() {
            let last = chunk_index + 1 == chunks;
            let byte_count = if last && chunk.len() <= 4 { 4 } else { 8 };
            for index in 0..byte_count {
                let byte = chunk.get(index).copied().unwrap_or(0);
                hash.hash = hash
                    .hash
                    .wrapping_mul(FUNNY_NUMBER2)
                    .wrapping_add(u32::from(byte));
            }
        }
    }
    hash.hash = hash.hash.wrapping_mul(if integer.negative {
        FUNNY_NUMBER4
    } else {
        FUNNY_NUMBER3
    });
}

fn legacy_hash_bitstring(
    hash: &mut LegacyAccumulator,
    bits: &BitString<'_>,
) -> Result<(), HashError> {
    if bits.bit_len > bits.bytes.len().saturating_mul(8) {
        return Err(invalid("bit length exceeds supplied bytes"));
    }
    let full_len = bits.bit_len / 8;
    let tail_bits = bits.bit_len % 8;
    for byte in &bits.bytes[..full_len] {
        hash.hash = hash
            .hash
            .wrapping_mul(FUNNY_NUMBER1)
            .wrapping_add(u32::from(*byte));
    }
    if tail_bits != 0 {
        let last = u32::from(bits.bytes[full_len] >> (8 - tail_bits));
        hash.hash = hash
            .hash
            .wrapping_mul(FUNNY_NUMBER1)
            .wrapping_add(last)
            .wrapping_mul(FUNNY_NUMBER12)
            .wrapping_add(tail_bits as u32);
    }
    // OTP `hash_binary_bytes` sets `bytesize = BYTE_SIZE(size)`, where
    // BYTE_SIZE is the count of complete bytes. The partial byte is folded
    // above but is not included in this final word.
    let byte_size = full_len as u32;
    hash.hash = hash
        .hash
        .wrapping_mul(FUNNY_NUMBER4)
        .wrapping_add(byte_size);
    Ok(())
}

fn make_hash_list<'a, S>(
    source: &'a S,
    hash: &mut LegacyAccumulator,
    stack: &mut Vec<LegacyWork<S::Node>>,
    first: S::Node,
) -> Result<(), HashError>
where
    S: TermSource<'a>,
{
    let mut current = first;
    loop {
        let TermView::Cons { head, tail } = source.view(current)? else {
            stack.push(LegacyWork::ListPost);
            stack.push(LegacyWork::Term(current));
            return Ok(());
        };
        if let Some(byte) = node_as_byte(source, head)? {
            hash.hash = hash
                .hash
                .wrapping_mul(FUNNY_NUMBER2)
                .wrapping_add(u32::from(byte));
            // The loop head re-projects the tail once, on the next
            // iteration: one view per cell and one for the terminal.
            current = tail;
            continue;
        }
        stack.push(LegacyWork::CdrPre(tail));
        stack.push(LegacyWork::Term(head));
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct IndexedMapSource {
        missing_second_pair: bool,
    }

    impl<'a> TermSource<'a> for IndexedMapSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            Ok(match node {
                0 => TermView::Map { size: 2 },
                1 => TermView::Atom(b"alpha"),
                2 => TermView::Integer(1),
                3 => TermView::Atom(b"beta"),
                4 => TermView::Integer(2),
                _ => {
                    return Err(HashError::InvalidSource {
                        detail: "unknown test node",
                    });
                }
            })
        }

        fn map_pair(&'a self, _node: Self::Node, index: usize) -> Option<(Self::Node, Self::Node)> {
            match index {
                0 => Some((1, 2)),
                1 if !self.missing_second_pair => Some((3, 4)),
                _ => None,
            }
        }
    }

    struct StreamingMapSource {
        visits: Cell<usize>,
        omit_second_pair: bool,
    }

    impl<'a> TermSource<'a> for StreamingMapSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            IndexedMapSource {
                missing_second_pair: false,
            }
            .view(node)
        }

        fn map_pair(
            &'a self,
            _node: Self::Node,
            _index: usize,
        ) -> Option<(Self::Node, Self::Node)> {
            panic!("the streaming override must not use indexed map access")
        }

        fn for_each_map_pair<F>(
            &'a self,
            _node: Self::Node,
            _size: usize,
            mut visit: F,
        ) -> Result<(), HashError>
        where
            F: FnMut(Self::Node, Self::Node),
        {
            self.visits.set(self.visits.get() + 1);
            visit(1, 2);
            if !self.omit_second_pair {
                visit(3, 4);
            }
            Ok(())
        }
    }

    #[test]
    fn streaming_map_override_matches_indexed_hash_without_index_access() {
        let indexed = IndexedMapSource {
            missing_second_pair: false,
        };
        let streaming = StreamingMapSource {
            visits: Cell::new(0),
            omit_second_pair: false,
        };

        assert_eq!(make_hash2(&streaming), make_hash2(&indexed));
        assert_eq!(streaming.visits.get(), 1);
    }

    #[test]
    fn default_map_iteration_reports_a_missing_indexed_pair() {
        let source = IndexedMapSource {
            missing_second_pair: true,
        };

        assert_eq!(
            make_hash2(&source),
            Err(HashError::InvalidSource {
                detail: "map pair missing",
            })
        );
    }

    #[test]
    fn streaming_map_override_must_visit_the_declared_pair_count() {
        let source = StreamingMapSource {
            visits: Cell::new(0),
            omit_second_pair: true,
        };

        assert_eq!(
            make_hash2(&source),
            Err(HashError::InvalidSource {
                detail: "map pair count differs from map size",
            })
        );
    }

    #[test]
    fn selected_block_hash_tracks_the_remaining_budget_exactly() {
        // Over-push: the remaining budget goes below zero and finish
        // refuses, so no digest is fabricated from a clamped count.
        let mut over = SelectedBlockHash::new(7, 3);
        over.push(b"abc");
        assert_eq!(over.remaining, Some(0));
        over.push(b"d");
        assert_eq!(over.remaining, None);
        assert_eq!(over.finish(), None);

        // A declared length of usize::MAX can never complete: the budget
        // decrements exactly and is never confused with a saturated zero.
        let mut unreachable = SelectedBlockHash::new(7, usize::MAX);
        unreachable.push(b"abc");
        assert_eq!(unreachable.remaining, Some(usize::MAX - 3));
        assert_eq!(unreachable.finish(), None);
    }

    /// One view per list cell, one per byte head, one to classify the
    /// terminal, and one to hash it: no cell is projected twice.
    struct CountingByteListSource {
        views: std::cell::Cell<usize>,
    }

    impl<'a> TermSource<'a> for CountingByteListSource {
        type Node = usize;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            self.views.set(self.views.get() + 1);
            Ok(match node {
                0 => TermView::Cons { head: 1, tail: 2 },
                1 => TermView::Integer(10),
                2 => TermView::Cons { head: 3, tail: 4 },
                3 => TermView::Integer(20),
                4 => TermView::Cons { head: 5, tail: 6 },
                5 => TermView::Integer(30),
                6 => TermView::Cons { head: 7, tail: 8 },
                7 => TermView::Integer(40),
                8 => TermView::Nil,
                _ => return Err(invalid("unknown counting node")),
            })
        }
    }

    #[test]
    fn byte_list_traversal_projects_each_node_once() {
        // The traversal views: the root, each of the four cons cells after
        // the first, each of the four byte heads, the terminal once to
        // classify it, and the terminal once to hash it.
        let expected_views = 11;

        let hash2_source = CountingByteListSource {
            views: std::cell::Cell::new(0),
        };
        let hash2 = make_hash2(&hash2_source).unwrap().hash;
        assert_eq!(hash2_source.views.get(), expected_views);

        let legacy_source = CountingByteListSource {
            views: std::cell::Cell::new(0),
        };
        let legacy = make_hash(&legacy_source).unwrap();
        assert_eq!(legacy_source.views.get(), expected_views);

        // The digests are stable across the projection-count change.
        assert_eq!(make_hash2(&hash2_source).unwrap().hash, hash2);
        assert_eq!(make_hash(&legacy_source).unwrap(), legacy);
    }

    #[test]
    fn selected_block_hash_matches_one_shot_across_chunk_boundaries() {
        let payload: Vec<u8> = (0..73u8).map(|i| i.wrapping_mul(37) ^ 0xa5).collect();
        for len in 0..=payload.len() {
            let slice = &payload[..len];
            let expected = block_hash(slice, 0x1234_5678);
            for step in [1usize, 2, 3, 5, 7, 11, 12, 13, 24, 31] {
                let mut stream = SelectedBlockHash::new(0x1234_5678, len);
                for chunk in slice.chunks(step) {
                    stream.push(chunk);
                }
                assert_eq!(stream.finish(), Some(expected), "len={len} step={step}");
            }
        }

        // Length mismatch returns None rather than fabricating a digest.
        let mut short = SelectedBlockHash::new(0, 10);
        short.push(b"abc");
        assert_eq!(short.finish(), None);

        // Multi-iovec final tail reproduces OTP's `erts_iov_block_hash` rule:
        // the supplied last-segment length (2) bounds the tail ladder over
        // the buffered bytes ("abcde" -> tail "ab"), while `total_len` still
        // folds all five bytes into `c`.
        let mut split_tail = SelectedBlockHash::new(99, 5);
        split_tail.push(b"abc");
        split_tail.push(b"de");
        assert_eq!(
            split_tail.finish_with_last_iov_segment_len(Some(2)),
            Some({
                let mut a = HCONST.wrapping_add(u32::from(b'a') | (u32::from(b'b') << 8));
                let mut b = HCONST;
                let mut c = 99u32.wrapping_add(5);
                (a, b, c) = mix(a, b, c);
                let _ = (a, b);
                c
            })
        );
    }

    #[test]
    fn selected_block_hash_refuses_over_push_and_unreachable_totals() {
        // Pushing past the declared length never yields a digest.
        let mut over = SelectedBlockHash::new(7, 3);
        over.push(b"abcd");
        assert_eq!(over.finish(), None);

        // A declared total that cannot be reached (the maximum count) can
        // never complete, so no digest is fabricated.
        let mut unreachable = SelectedBlockHash::new(7, usize::MAX);
        unreachable.push(b"abc");
        assert_eq!(unreachable.finish(), None);
    }

    /// A native record with a field count outside the hashable arity
    /// domain is refused up front instead of overflowing the definition
    /// arity fold.
    struct OversizedRecordSource;

    impl<'a> TermSource<'a> for OversizedRecordSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            match node {
                0 => Ok(TermView::NativeRecord {
                    module: b"m",
                    name: b"r",
                    exported: true,
                    field_count: usize::MAX,
                    value_order: RecordValueOrder::AtomTableIndex,
                }),
                _ => Ok(TermView::Integer(1)),
            }
        }

        fn record_field(&'a self, _node: Self::Node, _index: usize) -> Option<RecordField<'a, u8>> {
            Some(RecordField {
                name: b"f",
                atom_table_index: Some(1),
                value: 1,
            })
        }
    }

    #[test]
    fn oversized_record_field_count_is_refused() {
        assert_eq!(
            make_hash2(&OversizedRecordSource).map(|outcome| outcome.hash),
            Err(invalid(
                "native-record field count exceeds the hashable arity domain"
            ))
        );
    }

    /// A native record whose value order cannot be reconstructed is
    /// refused before any field projection, so an inconsistent source's
    /// ordering refusal wins over its projection errors.
    struct UnavailableOrderSource;

    impl<'a> TermSource<'a> for UnavailableOrderSource {
        type Node = u8;

        fn root(&'a self) -> Self::Node {
            0
        }

        fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
            match node {
                0 => Ok(TermView::NativeRecord {
                    module: b"m",
                    name: b"r",
                    exported: true,
                    field_count: 2,
                    value_order: RecordValueOrder::Unavailable,
                }),
                _ => Ok(TermView::Integer(1)),
            }
        }

        // Inconsistent metadata: no field is projectable even though the
        // record declares two.
        fn record_field(&'a self, _node: Self::Node, _index: usize) -> Option<RecordField<'a, u8>> {
            None
        }
    }

    #[test]
    fn unavailable_order_is_refused_before_field_projection() {
        assert_eq!(
            make_hash2(&UnavailableOrderSource).map(|outcome| outcome.hash),
            Err(HashError::NonPortableNativeRecordOrder { field_count: 2 })
        );
    }

    /// A machine integer outside the OTP small range hashes exactly like
    /// the equivalent bignum, without materialising an owned magnitude.
    struct MachineInteger(i64);

    impl<'a> TermSource<'a> for MachineInteger {
        type Node = ();

        fn root(&'a self) {}

        fn view(&'a self, (): ()) -> Result<TermView<'a, ()>, HashError> {
            Ok(TermView::Integer(self.0))
        }
    }

    struct MagnitudeBytes {
        negative: bool,
        bytes: Vec<u8>,
    }

    impl<'a> TermSource<'a> for MagnitudeBytes {
        type Node = ();

        fn root(&'a self) {}

        fn view(&'a self, (): ()) -> Result<TermView<'a, ()>, HashError> {
            Ok(TermView::BigInteger(BigInteger {
                negative: self.negative,
                magnitude_le: Cow::Borrowed(&self.bytes),
            }))
        }
    }

    #[test]
    fn machine_integers_outside_the_small_range_hash_like_bignums() {
        for value in [
            MAX_SMALL + 1,
            MIN_SMALL - 1,
            1 << 62,
            -(1 << 62),
            i64::MAX,
            i64::MIN + 1,
        ] {
            let via_integer = make_hash2(&MachineInteger(value)).unwrap().hash;
            let via_bignum = make_hash2(&MagnitudeBytes {
                negative: value < 0,
                bytes: value.unsigned_abs().to_le_bytes().to_vec(),
            })
            .unwrap()
            .hash;
            assert_eq!(
                via_integer, via_bignum,
                "machine integer {value} must hash like its bignum"
            );
        }
    }
}
