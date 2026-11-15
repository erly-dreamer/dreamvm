//! `erlang:phash2/1,2` and legacy `erlang:phash/2`.
//!
//! The representation-neutral algorithms live in `erly-term-hash`; the
//! borrowed DREAM adapter lives in `dreamvm-term`. This module owns only the
//! BIF range, exception, and reduction-accounting contracts plus the
//! Rust-callable service facade.

use dreamvm_bif_traits::{BifArgs, NativeCall, TermNumber, TermRef};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingPortableHashAlgorithm, YieldingPortableHashStep, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{LexicalTermClass, RegionSetPortableHashAlgorithm};

const PORTABLE_HASH_WORK_PER_SLICE: u32 = 256;

/// OTP spends `ITERATIONS_PER_RED` (64) loop iterations a reduction in
/// `erl_term_hashing.c`. The resident hasher counts a begin, an end and a leaf
/// as separate events where OTP's loop makes about half as many iterations, so
/// two events are one iteration.
const PORTABLE_HASH_EVENTS_PER_REDUCTION: u32 = 128;

/// Maximum flat byte-aligned binary size handled synchronously by `phash2`.
const FAST_PHASH2_BINARY_MAX_BYTES: usize = 4_096;

/// Maximum visited nodes handled synchronously for shallow tuples and lists
/// that exceed [`RegionSetTermRef::try_portable_hash_bounded`]'s zero-reduction
/// event cap.
const FAST_PHASH2_MAX_NODES: usize = 64;

#[derive(Clone, Copy)]
enum PortableHashResult {
    Hash2Default,
    Hash2Range(YieldingRootId),
    LegacyRange(YieldingRootId),
}

impl PortableHashResult {
    const fn algorithm(self) -> YieldingPortableHashAlgorithm {
        match self {
            Self::Hash2Default | Self::Hash2Range(_) => YieldingPortableHashAlgorithm::Hash2,
            Self::LegacyRange(_) => YieldingPortableHashAlgorithm::Legacy,
        }
    }
}

struct PortableHashSeed {
    result: PortableHashSeedResult,
}

#[derive(Clone, Copy)]
enum PortableHashSeedResult {
    Hash2Default,
    Hash2Range,
    LegacyRange,
}

impl YieldingBifSeed for PortableHashSeed {
    fn root_seed_count(&self) -> usize {
        match self.result {
            PortableHashSeedResult::Hash2Default => 1,
            PortableHashSeedResult::Hash2Range | PortableHashSeedResult::LegacyRange => 2,
        }
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (source, result) = match (self.result, roots) {
            (PortableHashSeedResult::Hash2Default, [source]) => {
                (*source, PortableHashResult::Hash2Default)
            }
            (PortableHashSeedResult::Hash2Range, [source, range]) => {
                (*source, PortableHashResult::Hash2Range(*range))
            }
            (PortableHashSeedResult::LegacyRange, [source, range]) => {
                (*source, PortableHashResult::LegacyRange(*range))
            }
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(PortableHashContinuation {
            source,
            result,
            range: None,
            pending_terminal: None,
            events: 0,
        }))
    }
}

#[derive(Clone, Copy)]
enum PortableHashTerminal {
    Return(u64),
    Badarg,
}

struct PortableHashContinuation {
    source: YieldingRootId,
    result: PortableHashResult,
    range: Option<u64>,
    /// Retains the completed hash after the resident hash session is retired.
    pending_terminal: Option<PortableHashTerminal>,
    /// Hash events spent since the last whole reduction was billed.
    events: u32,
}

impl PortableHashContinuation {
    fn bill(&mut self, work: u32) -> u32 {
        let total = self.events.saturating_add(work);
        self.events = total % PORTABLE_HASH_EVENTS_PER_REDUCTION;
        total / PORTABLE_HASH_EVENTS_PER_REDUCTION
    }

    fn prepare_range(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<bool, YieldingResumeFailure> {
        let range_root = match self.result {
            PortableHashResult::Hash2Default => return Ok(true),
            PortableHashResult::Hash2Range(root) | PortableHashResult::LegacyRange(root) => root,
        };
        if self.range.is_some() {
            return Ok(true);
        }
        let Some(range) = context.portable_hash_range(range_root)? else {
            return Ok(false);
        };
        self.range = Some(range);
        Ok(true)
    }

    fn final_value(&self, hash: u32) -> Result<u64, YieldingResumeFailure> {
        match self.result {
            PortableHashResult::Hash2Default => Ok(u64::from(hash & ((1u32 << 27) - 1))),
            PortableHashResult::Hash2Range(_) => {
                let range = self.range.ok_or(YieldingResumeFailure::BackendInvariant)?;
                Ok(if range == (1u64 << 32) {
                    u64::from(hash)
                } else {
                    u64::from(hash) % range
                })
            }
            PortableHashResult::LegacyRange(_) => {
                let range = self.range.ok_or(YieldingResumeFailure::BackendInvariant)?;
                Ok(if range == (1u64 << 32) {
                    u64::from(hash) + 1
                } else {
                    1 + u64::from(hash) % range
                })
            }
        }
    }
}

impl YieldingBifContinuation for PortableHashContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0;
        if self.pending_terminal.is_none() {
            if !self.prepare_range(context)? {
                self.pending_terminal = Some(PortableHashTerminal::Badarg);
            } else {
                // A slice keeps advancing while it makes progress, so a hash
                // that needs stack capacity every few events is not split into
                // one slice per event; each slice that bills nothing costs the
                // scheduler a reduction.
                let mut spent = 0_u32;
                let mut idle = 0;
                loop {
                    match context.advance_portable_hash(
                        self.source,
                        self.result.algorithm(),
                        PORTABLE_HASH_WORK_PER_SLICE,
                    )? {
                        YieldingPortableHashStep::Pending { work } => {
                            spent = spent.saturating_add(work);
                            idle = if work == 0 { idle + 1 } else { 0 };
                            if spent >= PORTABLE_HASH_WORK_PER_SLICE || idle > 2 {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: self.bill(spent),
                                });
                            }
                        }
                        YieldingPortableHashStep::Badarg => {
                            reductions = 1;
                            self.pending_terminal = Some(PortableHashTerminal::Badarg);
                            break;
                        }
                        YieldingPortableHashStep::Ready { hash, work } => {
                            reductions = self.bill(spent.saturating_add(work));
                            self.pending_terminal =
                                Some(PortableHashTerminal::Return(self.final_value(hash)?));
                            break;
                        }
                    }
                }
            }
        }
        let pending = self
            .pending_terminal
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let terminal = match pending {
            PortableHashTerminal::Return(value) => {
                context.return_term(&[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.unsigned_integer(value)?;
                    builder.select_result(value)
                })
            }
            PortableHashTerminal::Badarg => context.raise_badarg(),
        };
        match terminal {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions }),
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded {
                reductions: reductions.max(1),
            }),
            Err(failure) => Err(failure),
        }
    }
}

fn start_portable_hash(result: PortableHashSeedResult) -> YieldingBifStart {
    YieldingBifStart::new(PortableHashSeed { result })
}

const HASH2_CONST: u32 = 0x9e37_79b9;
const HASH2_CONST_2: u32 = 0x3c6e_f372;
const HASH2_CONST_3: u32 = 0xdaa6_6d2b;
const HASH2_CONST_4: u32 = 0x78dd_e6e4;
const HASH2_CONST_9: u32 = 0x8ff3_4781;
const HASH2_CONST_10: u32 = 0x2e2a_c13a;
const HASH2_CONST_11: u32 = 0xcc62_3af3;
const HASH2_CONST_12: u32 = 0x6a99_b4ac;
const HASH2_CONST_13: u32 = 0x08d1_2e65;
const HASH2_NIL_SEED: u32 = 3_468_870_702;
const HASH2_NIL_DEF: u32 = 0x02;
const OTP_MAX_SMALL: i64 = (1_i64 << 59) - 1;
const OTP_MIN_SMALL: i64 = -(1_i64 << 59);

#[inline]
#[allow(clippy::many_single_char_names)]
fn hash2_mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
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

struct Hash2State {
    hash: u32,
    nodes_left: usize,
    binary_bytes_left: usize,
    events: usize,
}

impl Hash2State {
    fn new() -> Self {
        Self {
            hash: 0,
            nodes_left: FAST_PHASH2_MAX_NODES,
            binary_bytes_left: FAST_PHASH2_BINARY_MAX_BYTES,
            events: 0,
        }
    }

    #[inline]
    fn uint32_hash_2(&mut self, e1: u32, e2: u32, aconst: u32) {
        let a = aconst.wrapping_add(e1);
        let b = aconst.wrapping_add(e2);
        let (_, _, c) = hash2_mix(a, b, self.hash);
        self.hash = c;
    }

    #[inline]
    fn uint32_hash(&mut self, value: u32, aconst: u32) {
        self.uint32_hash_2(value, 0, aconst);
    }

    #[inline]
    fn sint32_hash(&mut self, value: i32, aconst: u32) {
        if value < 0 {
            self.uint32_hash(i64::from(value).unsigned_abs() as u32, aconst);
        }
        self.uint32_hash(value as u32, aconst);
    }

    fn take_node(&mut self) -> bool {
        let Some(next) = self.nodes_left.checked_sub(1) else {
            return false;
        };
        self.nodes_left = next;
        true
    }
}

fn hash2_block(block: &[u8], initval: u32) -> u32 {
    let mut a = HASH2_CONST;
    let mut b = HASH2_CONST;
    let mut c = initval;
    let remainder = block.len() % 12;
    let loop_end = block.len() - remainder;
    let mut index = 0;

    while index < loop_end {
        a = a.wrapping_add(
            u32::from(block[index])
                + (u32::from(block[index + 1]) << 8)
                + (u32::from(block[index + 2]) << 16)
                + (u32::from(block[index + 3]) << 24),
        );
        b = b.wrapping_add(
            u32::from(block[index + 4])
                + (u32::from(block[index + 5]) << 8)
                + (u32::from(block[index + 6]) << 16)
                + (u32::from(block[index + 7]) << 24),
        );
        c = c.wrapping_add(
            u32::from(block[index + 8])
                + (u32::from(block[index + 9]) << 8)
                + (u32::from(block[index + 10]) << 16)
                + (u32::from(block[index + 11]) << 24),
        );
        (a, b, c) = hash2_mix(a, b, c);
        index += 12;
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
    hash2_mix(a, b, c).2
}

fn hash2_atom_name(name: &[u8]) -> u32 {
    let mut hash = 0_u32;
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

fn hash2_small_integer(state: &mut Hash2State, value: i64) {
    if ((value >> 27).wrapping_add(1) as u64) < 2 {
        state.sint32_hash(value as i32, HASH2_CONST);
    } else {
        let (constant, magnitude) = if value < 0 {
            (HASH2_CONST_10, value.unsigned_abs())
        } else {
            (HASH2_CONST_11, value as u64)
        };
        state.uint32_hash_2(magnitude as u32, (magnitude >> 32) as u32, constant);
    }
}

fn hash2_byte_binary(state: &mut Hash2State, bytes: &[u8]) -> bool {
    let Some(next_budget) = state.binary_bytes_left.checked_sub(bytes.len()) else {
        return false;
    };
    state.binary_bytes_left = next_budget;
    state.events = state.events.saturating_add(2 + bytes.len().div_ceil(8));
    let constant = HASH2_CONST_13.wrapping_add(state.hash);
    state.hash = if bytes.is_empty() {
        constant
    } else {
        hash2_block(bytes, constant)
    };
    true
}

fn hash2_bounded_node(state: &mut Hash2State, term: TermRef<'_>) -> Option<()> {
    if !state.take_node() {
        return None;
    }
    match term.class().ok()? {
        LexicalTermClass::Nil => {
            state.events += 1;
            if state.hash == 0 {
                state.hash = HASH2_NIL_SEED;
            } else {
                state.uint32_hash(HASH2_NIL_DEF, HASH2_CONST_2);
            }
            Some(())
        }
        LexicalTermClass::Atom => {
            state.events += 1;
            let atom = term.as_atom().ok().flatten()?;
            let value = hash2_atom_name(atom.as_bytes());
            if state.hash == 0 {
                state.hash = value;
            } else {
                state.uint32_hash(value, HASH2_CONST_3);
            }
            Some(())
        }
        LexicalTermClass::Integer => {
            if let Some(value) = term.as_small() {
                state.events += 1;
                hash2_small_integer(state, value);
                return Some(());
            }
            let Some(TermNumber::Integer(bigint)) = term.as_number().ok().flatten() else {
                return None;
            };
            if let Ok(small) = i64::try_from(&bigint)
                && (OTP_MIN_SMALL..=OTP_MAX_SMALL).contains(&small)
            {
                state.events += 1;
                hash2_small_integer(state, small);
                return Some(());
            }
            let (negative, magnitude_le) = {
                let (sign, bytes) = bigint.to_bytes_le();
                (sign == num_bigint::Sign::Minus, bytes)
            };
            let trimmed_len = magnitude_le
                .iter()
                .rposition(|&b| b != 0)
                .map_or(0, |i| i + 1);
            let bytes = &magnitude_le[..trimmed_len];
            let constant = if negative {
                HASH2_CONST_10
            } else {
                HASH2_CONST_11
            };
            if bytes.is_empty() {
                state.events += 2;
                state.uint32_hash_2(0, 0, constant);
            } else {
                state.events += 2 + bytes.chunks(8).len();
                for chunk in bytes.chunks(8) {
                    let mut digit = 0_u64;
                    for (index, &byte) in chunk.iter().enumerate() {
                        digit |= u64::from(byte) << (index * 8);
                    }
                    state.uint32_hash_2(digit as u32, (digit >> 32) as u32, constant);
                }
            }
            Some(())
        }
        LexicalTermClass::Float => {
            state.events += 1;
            let Some(TermNumber::Float(raw)) = term.as_number().ok().flatten() else {
                return None;
            };
            let value = if raw == 0.0 { 0.0 } else { raw };
            let bits = value.to_bits();
            state.uint32_hash_2((bits >> 32) as u32, bits as u32, HASH2_CONST_12);
            Some(())
        }
        LexicalTermClass::Binary { bit_len } => {
            if bit_len % 8 != 0 || bit_len > (state.binary_bytes_left as u64) * 8 {
                return None;
            }
            term.with_binary_bytes(|bytes| hash2_byte_binary(state, bytes))
                .ok()
                .flatten()
                .filter(|&ok| ok)
                .map(|_| ())
        }
        LexicalTermClass::Tuple { arity } => {
            state.events += 2 + arity;
            state.uint32_hash(arity as u32, HASH2_CONST_9);
            if arity == 0 {
                return Some(());
            }
            term.with_tuple(|elements| {
                for index in 0..arity {
                    elements
                        .with_element(index, |elem| hash2_bounded_node(state, elem))
                        .ok()
                        .flatten()?;
                }
                Some(())
            })
            .ok()
            .flatten()
            .flatten()
        }
        LexicalTermClass::ListCell => hash2_bounded_list(state, term, 0, 0),
        LexicalTermClass::Pid
        | LexicalTermClass::Port
        | LexicalTermClass::Reference
        | LexicalTermClass::Map { .. }
        | LexicalTermClass::Function
        | LexicalTermClass::NativeRecord { .. }
        | LexicalTermClass::Resource => None,
    }
}

fn hash2_bounded_list(
    state: &mut Hash2State,
    cons: TermRef<'_>,
    mut packed: u32,
    mut count: u32,
) -> Option<()> {
    state.events += 2;
    cons.with_cons(|head, tail| {
        if let Some(byte) = head.as_small().and_then(|v| u8::try_from(v).ok()) {
            packed = (packed << 8).wrapping_add(u32::from(byte));
            if count == 3 {
                state.uint32_hash(packed, HASH2_CONST_4);
                count = 0;
                packed = 0;
            } else {
                count += 1;
            }
            if matches!(tail.class().ok()?, LexicalTermClass::ListCell) {
                if !state.take_node() {
                    return None;
                }
                return hash2_bounded_list(state, tail, packed, count);
            }
            if count > 0 {
                state.uint32_hash(packed, HASH2_CONST_4);
            }
            return hash2_bounded_node(state, tail);
        }
        if count > 0 {
            state.uint32_hash(packed, HASH2_CONST_4);
        }
        hash2_bounded_node(state, head)?;
        hash2_bounded_node(state, tail)
    })
    .ok()
    .flatten()
    .flatten()
}

fn try_hash2_bounded_term(term: TermRef<'_>) -> Option<(u32, usize)> {
    match term.class().ok()? {
        LexicalTermClass::Binary { bit_len } => {
            if bit_len % 8 != 0 || bit_len > (FAST_PHASH2_BINARY_MAX_BYTES as u64) * 8 {
                return None;
            }
            let mut state = Hash2State::new();
            let ok = term
                .with_binary_bytes(|bytes| hash2_byte_binary(&mut state, bytes))
                .ok()
                .flatten()?;
            ok.then_some((state.hash, state.events))
        }
        LexicalTermClass::Tuple { .. } | LexicalTermClass::ListCell => {
            let mut state = Hash2State::new();
            hash2_bounded_node(&mut state, term)?;
            Some((state.hash, state.events))
        }
        _ => None,
    }
}

fn reduce_portable_hash(result: PortableHashSeedResult, range: Option<u64>, hash: u32) -> u64 {
    match result {
        PortableHashSeedResult::Hash2Default => u64::from(hash & ((1_u32 << 27) - 1)),
        PortableHashSeedResult::Hash2Range => {
            let range = range.expect("Hash2Range requires validated range");
            if range == (1_u64 << 32) {
                u64::from(hash)
            } else {
                u64::from(hash) % range
            }
        }
        PortableHashSeedResult::LegacyRange => {
            let range = range.expect("LegacyRange requires validated range");
            if range == (1_u64 << 32) {
                u64::from(hash) + 1
            } else {
                1 + u64::from(hash) % range
            }
        }
    }
}

fn try_fast_portable_hash<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: PortableHashSeedResult,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    let range = match result {
        PortableHashSeedResult::Hash2Default => None,
        PortableHashSeedResult::Hash2Range | PortableHashSeedResult::LegacyRange => {
            let Ok(Ok(Some(range))) =
                args.with_term_ref(1, |r| r.with_joined(|j| j.portable_hash_range_u64()))
            else {
                return None;
            };
            Some(range)
        }
    };
    let alg = match result {
        PortableHashSeedResult::Hash2Default | PortableHashSeedResult::Hash2Range => {
            RegionSetPortableHashAlgorithm::Hash2
        }
        PortableHashSeedResult::LegacyRange => RegionSetPortableHashAlgorithm::Legacy,
    };
    if let Ok(Ok(Some(hash))) =
        args.with_term_ref(0, |t| t.with_joined(|j| j.try_portable_hash_bounded(alg)))
    {
        let value = reduce_portable_hash(result, range, hash);
        return call.return_small(args, value as i64).ok();
    }
    if matches!(result, PortableHashSeedResult::LegacyRange) {
        return None;
    }
    let Ok(Some((hash, events))) = args.with_term_ref(0, try_hash2_bounded_term) else {
        return None;
    };
    let reductions = u32::try_from(events).unwrap_or(u32::MAX) / PORTABLE_HASH_EVENTS_PER_REDUCTION;
    if reductions > 0 && reductions >= call.reductions_remaining() {
        return None;
    }
    let value = reduce_portable_hash(result, range, hash);
    let outcome = call.return_small(args, value as i64).ok()?;
    if reductions > 0 {
        call.charge_extra_reductions(reductions);
    }
    Some(outcome)
}

/// Selected `erlang:phash2/1` through the synchronous bounded fast path or the
/// resident yielding authority.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash2_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_portable_hash(call, args, PortableHashSeedResult::Hash2Default)
    {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::Hash2Default,
    ))
}

/// Selected `erlang:phash2/2` through the synchronous bounded fast path or the
/// resident yielding authority.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash2",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash2_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_portable_hash(call, args, PortableHashSeedResult::Hash2Range) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::Hash2Range,
    ))
}

/// Selected legacy `erlang:phash/2` through the synchronous bounded fast path
/// or the resident yielding authority.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "phash",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_phash_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_portable_hash(call, args, PortableHashSeedResult::LegacyRange) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_portable_hash(
        PortableHashSeedResult::LegacyRange,
    ))
}

#[cfg(test)]
mod phash2_fast_tests {
    use super::*;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        NativeOutcome, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        BuiltTerm, ExecutionWord, OwnedBinaryBytes, OwnedBitstringBytes, PreparedTermBuildPlan,
        RegionSetFragmentInstallVHeapBase, RegionSetOwner, RegionSetPinnedTerm,
        RegionSetTermBuildRejection, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry,
    };
    use erly_etf::{EtfFloat, portable_hash};
    use erly_symbols::{Atom, Pid, Port, Ref};

    struct ResidentArgs {
        _runtime: VmIdentityRuntimeOwner,
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        words: Vec<ExecutionWord>,
    }

    impl ResidentArgs {
        fn new() -> Self {
            Self::with_domain(VmIdentityDomain::new())
        }

        fn with_domain(domain: VmIdentityDomain) -> Self {
            let runtime = VmIdentityRuntimeOwner::new(domain);
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let owner = RegionSetOwner::new_empty(&lease).unwrap();
            Self {
                _runtime: runtime,
                owner,
                lease,
                words: Vec::new(),
            }
        }

        fn clear_args(&mut self) {
            self.words.clear();
        }

        fn push_arg(
            &mut self,
            build: impl for<'b> FnOnce(
                &mut dreamvm_term::TermBuilder<'b>,
            )
                -> Result<BuiltTerm<'b>, RegionSetTermBuildRejection>,
        ) {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = build(builder)?;
                builder.select_result(value)
            })
            .unwrap()
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
            let word = self
                .owner
                .install_prepared_term_build(
                    &self.lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
                .exported_root;
            self.words.push(word);
        }

        fn with_arg(
            mut self,
            build: impl for<'b> FnOnce(
                &mut dreamvm_term::TermBuilder<'b>,
            )
                -> Result<BuiltTerm<'b>, RegionSetTermBuildRejection>,
        ) -> Self {
            self.push_arg(build);
            self
        }
    }

    impl TermScopeBackend for ResidentArgs {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let Some(&word) = self.words.get(index) else {
                return Err(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                });
            };
            self.owner
                .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            _left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn argument_structural_len(&self, _index: usize) -> Result<u32, BifArgAccessRejection> {
            Ok(1)
        }
    }

    struct CallBackend {
        reductions_remaining: u32,
        small: Option<i64>,
    }

    impl NativeCallBackend for CallBackend {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_small(&mut self, value: i64) -> bool {
            self.small = Some(value);
            true
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            _exception: dreamvm_bif_traits::ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            false
        }

        fn reductions_remaining(&self) -> u32 {
            self.reductions_remaining
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Small { value: i64, extra_reds: u32 },
        Yielding,
    }

    fn invoke(
        args_holder: &ResidentArgs,
        reductions_remaining: u32,
        bif: for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>,
    ) -> Outcome {
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, args_holder);
        let args = BifArgs::from_scope(scope);
        let mut backend = CallBackend {
            reductions_remaining,
            small: None,
        };
        let mut call = NativeCall::from_backend(&brand, &mut backend);
        let outcome = bif(&mut call, args);
        let extra_reds = call.take_extra_reductions();
        match outcome {
            NativeOutcome::Return(_) => Outcome::Small {
                value: backend.small.expect("small return installed"),
                extra_reds,
            },
            NativeOutcome::YieldingBifStart(_) => {
                assert_eq!(extra_reds, 0);
                Outcome::Yielding
            }
            _ => panic!("unexpected NativeOutcome"),
        }
    }

    fn etf_atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).unwrap()
    }

    fn etf_bigint(value: &num_bigint::BigInt) -> erly_etf::Term {
        let (sign, digits) = value.to_bytes_le();
        erly_etf::Term::BigInt(erly_etf::BigInt {
            sign: if sign == num_bigint::Sign::Minus {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits,
        })
    }

    fn etf_int(value: i64) -> erly_etf::Term {
        if let Ok(byte) = u8::try_from(value) {
            erly_etf::Term::SmallInteger(byte)
        } else if let Ok(small32) = i32::try_from(value) {
            erly_etf::Term::Integer(small32)
        } else {
            etf_bigint(&num_bigint::BigInt::from(value))
        }
    }

    type CaseBuilder = Box<
        dyn for<'b> Fn(
            &mut dreamvm_term::TermBuilder<'b>,
        ) -> Result<BuiltTerm<'b>, RegionSetTermBuildRejection>,
    >;

    #[test]
    fn fast_phash2_matches_etf_oracle_across_supported_term_families() {
        let id_domain = VmIdentityDomain::new();
        let res_pid = id_domain.mint_pid(42, 7).unwrap();
        let res_port = id_domain.mint_port(91).unwrap();
        let res_ref = id_domain.mint_ref([123, 456, 789]).unwrap();

        let etf_pid = Pid::new(res_pid.node_atom(), 42, 7, 0);
        let etf_port = Port::new(res_pid.node_atom(), 91, 0);
        let etf_ref = Ref::new(res_pid.node_atom(), 0, &[123, 456, 789]).unwrap();

        let large_bin_payload: Vec<u8> = (0_usize..4_096)
            .map(|i| (i.wrapping_mul(17) & 0xff) as u8)
            .collect();
        let medium_bin_payload = vec![0x5a_u8; 1_500];

        let big_pos: num_bigint::BigInt = num_bigint::BigInt::from(1_u128 << 80) + 12345;
        let big_neg: num_bigint::BigInt = -num_bigint::BigInt::from(1_u128 << 96) - 99;

        let cases: Vec<(erly_etf::Term, CaseBuilder)> = vec![
            (
                erly_etf::Term::Atom(etf_atom("foo")),
                Box::new(|b| b.atom(etf_atom("foo"))),
            ),
            (
                erly_etf::Term::Atom(etf_atom("åäö")),
                Box::new(|b| b.atom(etf_atom("åäö"))),
            ),
            (erly_etf::Term::Nil, Box::new(|b| b.nil())),
            (etf_int(0), Box::new(|b| b.small(0))),
            (etf_int(-1), Box::new(|b| b.small(-1))),
            (etf_int(134_217_728), Box::new(|b| b.small(134_217_728))),
            (etf_int(-134_217_729), Box::new(|b| b.small(-134_217_729))),
            (
                etf_bigint(&big_pos),
                Box::new(move |b| b.bigint(big_pos.clone())),
            ),
            (
                etf_bigint(&big_neg),
                Box::new(move |b| b.bigint(big_neg.clone())),
            ),
            (
                erly_etf::Term::Float(EtfFloat::try_from(0.0).unwrap()),
                Box::new(|b| b.float(0.0)),
            ),
            (
                erly_etf::Term::Float(EtfFloat::try_from(-0.0).unwrap()),
                Box::new(|b| b.float(-0.0)),
            ),
            (
                erly_etf::Term::Float(EtfFloat::try_from(-12.345).unwrap()),
                Box::new(|b| b.float(-12.345)),
            ),
            (
                erly_etf::Term::Binary(vec![]),
                Box::new(|b| b.binary(OwnedBinaryBytes::from_vec(vec![]))),
            ),
            (
                erly_etf::Term::Binary(b"hello".to_vec()),
                Box::new(|b| b.binary(OwnedBinaryBytes::from_vec(b"hello".to_vec()))),
            ),
            (
                erly_etf::Term::Binary(medium_bin_payload.clone()),
                Box::new(move |b| b.binary(OwnedBinaryBytes::from_vec(medium_bin_payload.clone()))),
            ),
            (
                erly_etf::Term::Binary(large_bin_payload.clone()),
                Box::new(move |b| b.binary(OwnedBinaryBytes::from_vec(large_bin_payload.clone()))),
            ),
            (
                erly_etf::Term::Pid(etf_pid),
                Box::new(move |b| b.pid(res_pid.clone())),
            ),
            (
                erly_etf::Term::Port(etf_port),
                Box::new(move |b| b.port(res_port.clone())),
            ),
            (
                erly_etf::Term::Reference(etf_ref),
                Box::new(move |b| b.reference(res_ref.clone())),
            ),
            (erly_etf::Term::Tuple(vec![]), Box::new(|b| b.tuple(&[]))),
            (
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(etf_atom("ok")),
                    erly_etf::Term::List {
                        elements: vec![
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                            erly_etf::Term::SmallInteger(3),
                            erly_etf::Term::SmallInteger(255),
                        ],
                        tail: Box::new(erly_etf::Term::Nil),
                    },
                    erly_etf::Term::Float(EtfFloat::try_from(-0.0).unwrap()),
                ]),
                Box::new(|b| {
                    let ok = b.atom(etf_atom("ok"))?;
                    let nil = b.nil()?;
                    let mut list = nil;
                    for v in [1, 2, 3, 255].into_iter().rev() {
                        let e = b.small(v)?;
                        list = b.cons(e, list)?;
                    }
                    let f = b.float(-0.0)?;
                    b.tuple(&[ok, list, f])
                }),
            ),
        ];

        let mut resident = ResidentArgs::with_domain(id_domain);
        for (etf, build) in &cases {
            resident.clear_args();
            resident.push_arg(|b| build(b));
            let expected1 = i64::from(portable_hash::phash2(etf).unwrap());
            match invoke(&resident, 4_000, bif_phash2_1_selected_inner) {
                Outcome::Small { value, .. } => {
                    assert_eq!(value, expected1, "phash2/1 mismatch on {etf:?}")
                }
                Outcome::Yielding => panic!("expected synchronous phash2/1 fast path for {etf:?}"),
            }

            resident.push_arg(|b| b.small(97));
            let expected2 = i64::from(portable_hash::phash2_range(etf, 97).unwrap().unwrap());
            match invoke(&resident, 4_000, bif_phash2_2_selected_inner) {
                Outcome::Small { value, .. } => {
                    assert_eq!(value, expected2, "phash2/2 mismatch on {etf:?}")
                }
                Outcome::Yielding => panic!("expected synchronous phash2/2 fast path for {etf:?}"),
            }
        }

        // Shallow containers up to 64 visited nodes exceeding try_portable_hash_bounded's 127-work limit.
        let tuple50_etf = erly_etf::Term::Tuple((0..50).map(etf_int).collect());
        let tuple50 = ResidentArgs::new().with_arg(|b| {
            let elems: Vec<_> = (0..50).map(|i| b.small(i)).collect::<Result<_, _>>()?;
            b.tuple(&elems)
        });
        assert_eq!(
            invoke(&tuple50, 4_000, bif_phash2_1_selected_inner),
            Outcome::Small {
                value: i64::from(portable_hash::phash2(&tuple50_etf).unwrap()),
                extra_reds: 0,
            }
        );

        // 30-byte list + tail triggers byte-list packing across 61 nodes (< 64) and > 127 events.
        let bytes30_etf = erly_etf::Term::List {
            elements: (0..30)
                .map(|i| erly_etf::Term::SmallInteger((i % 256) as u8))
                .collect(),
            tail: Box::new(erly_etf::Term::Atom(etf_atom("tail"))),
        };
        let bytes30 = ResidentArgs::new().with_arg(|b| {
            let mut acc = b.atom(etf_atom("tail"))?;
            for i in (0..30).rev() {
                let head = b.small(i % 256)?;
                acc = b.cons(head, acc)?;
            }
            Ok(acc)
        });
        let expected_bytes30 = i64::from(portable_hash::phash2(&bytes30_etf).unwrap());
        match invoke(&bytes30, 4_000, bif_phash2_1_selected_inner) {
            Outcome::Small { value, .. } => assert_eq!(value, expected_bytes30),
            Outcome::Yielding => panic!("expected synchronous fast path for 30-element byte list"),
        }
    }

    #[test]
    fn fast_phash2_falls_back_cleanly_on_maps_bitstrings_large_graphs_and_bad_range() {
        let map_arg = ResidentArgs::new().with_arg(|b| {
            let v = b.small(1)?;
            b.ordered_atom_map(&[(etf_atom("k"), v)])
        });
        assert_eq!(
            invoke(&map_arg, 4_000, bif_phash2_1_selected_inner),
            Outcome::Yielding
        );

        // Unaligned bitstrings above `try_portable_hash_bounded`'s 127-work budget
        // (128 64-bit chunks + Begin/End = 130 events) fall back cleanly to
        // YieldingBifStart.
        let bits_arg = ResidentArgs::new().with_arg(|b| {
            b.bitstring(OwnedBitstringBytes::try_from_vec(vec![0b1010_0000; 1_024], 8_191).unwrap())
        });
        assert_eq!(
            invoke(&bits_arg, 4_000, bif_phash2_1_selected_inner),
            Outcome::Yielding
        );

        let over_bin = ResidentArgs::new()
            .with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(vec![1_u8; 4_097])));
        assert_eq!(
            invoke(&over_bin, 4_000, bif_phash2_1_selected_inner),
            Outcome::Yielding
        );

        // 4,096-byte binary requires 4 reductions (514 events / 128), so budget <= 4 falls back.
        let max_bin = ResidentArgs::new()
            .with_arg(|b| b.binary(OwnedBinaryBytes::from_vec(vec![1_u8; 4_096])));
        assert_eq!(
            invoke(&max_bin, 4, bif_phash2_1_selected_inner),
            Outcome::Yielding
        );

        let tuple65 = ResidentArgs::new().with_arg(|b| {
            let elems: Vec<_> = (0..65).map(|i| b.small(i)).collect::<Result<_, _>>()?;
            b.tuple(&elems)
        });
        assert_eq!(
            invoke(&tuple65, 4_000, bif_phash2_1_selected_inner),
            Outcome::Yielding
        );

        let bad_range = ResidentArgs::new()
            .with_arg(|b| b.small(1))
            .with_arg(|b| b.small(0));
        assert_eq!(
            invoke(&bad_range, 4_000, bif_phash2_2_selected_inner),
            Outcome::Yielding
        );
    }
}
