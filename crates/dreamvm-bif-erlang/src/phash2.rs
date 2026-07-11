//! `erlang:phash2/1` and `erlang:phash2/2` -- the portable term hash.
//!
//! `phash2` is the canonical OTP portable hash. Maps, ETS partitioning, and
//! a great deal of user code depend on its *exact* values, so this is a
//! BEAM-exact reimplementation of OTP's `make_hash2`, not an approximation.
//! A subtly-wrong `phash2` is a silent BEAM-compat bug.
//!
//! ## What OTP computes
//!
//! The 32-bit core is `make_hash2(term)` (OTP `erts/emulator/beam/
//! erl_term_hashing.c`, `make_hash2_helper`). The two BIFs mask/reduce it:
//!
//! - `phash2(T)` returns `make_hash2(T) & ((1 << 27) - 1)` -- a value in
//!   `0 .. 2^27 - 1`. OTP source: `bif.c` `phash2_1`:
//!   `make_small(hash & ((1L << 27) - 1))`.
//! - `phash2(T, Range)` returns `make_hash2(T) % Range` -- a value in
//!   `0 .. Range - 1`. `Range` must be in `1 .. 2^32`; the special case
//!   `Range == 2^32` returns the full 32-bit hash unreduced. OTP source:
//!   `bif.c` `phash2_2`: `final_hash = hash % range` (range 0 means 2^32).
//!
//! `Range` outside `1 .. 2^32` raises `badarg`. OTP source: `phash2_2`
//! rejects `((u >> 16) >> 16) != 0` (i.e. `>= 2^32`) and `u == 0`.
//!
//! ## The algorithm (Bob Jenkins `lookup2` MIX over a per-type schedule)
//!
//! `make_hash2` walks the term, mixing 32-bit words into a running `hash`
//! via the `MIX` macro and per-type "magic" constants `HCONST_n =
//! (0x9e3779b9 * n) mod 2^32`. The traversal order, the constants, and the
//! word decomposition are all load-bearing; they are transcribed verbatim
//! from the OTP source and verified byte-for-byte against OTP-28 in the
//! crate's golden tests (`tests/phash2_oracle.rs`).
//!
//! Per-type rules (see the C source switch in `make_hash2_helper`):
//!
//! - **Small integer** (value in OTP's `MIN_SMALL .. MAX_SMALL`, i.e.
//!   `-2^59 .. 2^59 - 1` on a 64-bit system): if it fits in a signed 28-bit
//!   small it is mixed via `SINT32_HASH(value, HCONST)`; otherwise via
//!   `NOT_SSMALL28_HASH` (two 32-bit halves with `HCONST_11`/`HCONST_10`).
//! - **Bignum** (value outside the small range): mixed digit by digit as
//!   64-bit words, `HCONST_11` for non-negative, `HCONST_10` for negative.
//!   A single-word bignum produces the same hash as the `NOT_SSMALL28`
//!   path, so the small/big boundary is purely value-based.
//! - **Float**: positive-zero-normalised, then the two 32-bit halves are
//!   mixed (little-endian word order) with `HCONST_12`.
//! - **Atom**: `atom_hash` (a hashpjw variant over the atom's name bytes
//!   with OTP's latin1 clutch) is the seed when `hash == 0`, else mixed
//!   with `HCONST_3`.
//! - **Nil**: literal `3468870702` when `hash == 0`, else mixed with
//!   `HCONST_2`.
//! - **Pid**: the pid *number* (id) only, mixed with `HCONST_5` (serial is
//!   not hashed).
//! - **Port**: the 64-bit port number (low, high) mixed with `HCONST_6`.
//! - **Ref**: the first 32-bit id word mixed with `HCONST_7`.
//! - **Tuple**: arity mixed with `HCONST_9`, then each element in order.
//! - **List**: a string optimisation accumulates runs of bytes (0..255
//!   small integers) four-at-a-time with `HCONST_4`; non-byte elements
//!   recurse; the tail follows.
//! - **Map**: size mixed with `HCONST_16`, then each key/value pair is
//!   hashed *independently* (hash reset to 0) and the per-pair hashes are
//!   xor-folded so the result is independent of pair iteration order, then
//!   the fold is mixed back with `HCONST_19`.
//! - **Binary**: Jenkins `block_hash` over the bytes seeded with
//!   `HCONST_13 + hash`; trailing partial bits use `HCONST_15`. DREAM
//!   binaries are always byte-aligned with no tail bits at v0.4.
//! - **Fun (local)**: `UINT32_HASH_2(num_free, atom_hash(module), HCONST)`;
//!   `UINT32_HASH_2(index, old_uniq, HCONST)`; then each env element
//!   in the common traversal. OTP source: `make_hash2_helper` `FUN_SUBTAG`
//!   local-fun path.
//! - **Fun (external)**: `UINT32_HASH_2(arity, atom_hash(module), HCONST)`;
//!   `UINT32_HASH(atom_hash(function), HCONST_14)`. OTP source: same,
//!   external-fun path.
//! - **Resource**: DREAM additive extension. OTP has no equivalent type in
//!   `make_hash2`; a stable zero hash is emitted to avoid collisions in the
//!   data-structure sense while keeping the value consistent across DREAM
//!   releases.
//!
//! ## Verification
//!
//! Every term shape's expected value was captured from OTP 28.3 (the
//! `mise.toml`-pinned reference) via `erlang:phash2/1` and
//! `erlang:phash2(T, 1 bsl 32)` (full 32-bit hash) and asserted in
//! `tests/phash2_oracle.rs`. The constants and traversal were transcribed
//! from `erl_term_hashing.c` at OTP-28.
//! Fun hashing was added at v0.6 and follows the `make_hash2_helper`
//! `FUN_SUBTAG` arms (line ~1222 in OTP 29's `erl_term_hashing.c`).

use dreamvm_error::Exception;
use dreamvm_term::{AtomIndex, ReprOwned, ReprView, Term};
use num_traits::Signed;

// ---------------------------------------------------------------------------
// Bob Jenkins lookup2 constants and MIX
// ---------------------------------------------------------------------------

/// The golden ratio seed; OTP `HCONST`.
const HCONST: u32 = 0x9e37_79b9;

// HCONST_n = (HCONST * n) mod 2^32, transcribed from erl_term_hashing.c.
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
/// `HCONST_14 = (HCONST * 14) mod 2^32`. Used in the external-fun hash
/// (`UINT32_HASH(atom_hash(function), HCONST_14)` in `make_hash2_helper`,
/// `FUN_SUBTAG` external-fun path).
const HCONST_14: u32 = 0xa708_a81e;
const HCONST_15: u32 = 0x4540_21d7;
const HCONST_16: u32 = 0xe377_9b90;
const HCONST_19: u32 = 0xbe1e_08bb;
/// `HCONST_23 = (HCONST * 23) mod 2^32`. Used by the native-record hash
/// (`make_hash2_helper` `RECORD_SUBTAG`: `UINT32_HASH_2(field_count,
/// def_hash_val, HCONST_23)`).
const HCONST_23: u32 = HCONST.wrapping_mul(23);

/// OTP's value for an empty-list (`NIL`) seed when the running hash is 0.
/// OTP source: `make_hash2_helper`, `_TAG_IMMED2_NIL` arm: `hash = 3468870702UL`.
const NIL_SEED: u32 = 3_468_870_702;

/// OTP's `NIL_DEF` tag value mixed when nil is encountered with a non-zero
/// running hash. OTP source: `UINT32_HASH(NIL_DEF, HCONST_2)`.
///
/// `NIL_DEF` is the tag-scheme enum value for nil: `0x02` in OTP's
/// `tag_val_def` scheme (`erl_term.h`: `#define NIL_DEF 0x02`). This only
/// affects nil that appears with a non-zero running hash (e.g. the
/// terminating `[]` of a non-empty list), verified via the list oracle
/// entries.
const NIL_DEF: u32 = 0x02;

/// OTP's small-integer bit width on a 64-bit system: `SMALL_BITS = 60`.
/// Values in `MIN_SMALL ..= MAX_SMALL` are smalls; everything else is a
/// bignum. OTP source: `erl_term.h` `SMALL_BITS`, `MAX_SMALL`, `MIN_SMALL`.
const MAX_SMALL: i64 = (1i64 << 59) - 1;
const MIN_SMALL: i64 = -(1i64 << 59);

/// The Bob Jenkins `lookup2` MIX macro. Transcribed verbatim from
/// `erl_term_hashing.c`'s `MIX(a,b,c)`.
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

/// The running-hash accumulator. Holds the current `hash` word; the map
/// xor-fold (`hash_xor_pairs`) is threaded separately by `make_hash2`.
struct Hasher {
    hash: u32,
}

impl Hasher {
    #[inline]
    fn new() -> Self {
        Self { hash: 0 }
    }

    /// OTP `UINT32_HASH_2(Expr1, Expr2, AConst)`: mix two 32-bit words.
    #[inline]
    fn uint32_hash_2(&mut self, e1: u32, e2: u32, aconst: u32) {
        let a = aconst.wrapping_add(e1);
        let b = aconst.wrapping_add(e2);
        let (_, _, c) = mix(a, b, self.hash);
        self.hash = c;
    }

    /// OTP `UINT32_HASH(Expr, AConst)` == `UINT32_HASH_2(Expr, 0, AConst)`.
    #[inline]
    fn uint32_hash(&mut self, e: u32, aconst: u32) {
        self.uint32_hash_2(e, 0, aconst);
    }

    /// OTP `SINT32_HASH(Expr, AConst)`. Note the documented quirk: a
    /// negative value is mixed twice (once as `-y`, once as `y`).
    #[inline]
    fn sint32_hash(&mut self, value: i32, aconst: u32) {
        if value < 0 {
            self.uint32_hash((value as i64).unsigned_abs() as u32, aconst);
        }
        self.uint32_hash(value as u32, aconst);
    }
}

// ---------------------------------------------------------------------------
// atom_hash (hashpjw with OTP latin1 clutch)
// ---------------------------------------------------------------------------

/// OTP's `atom_hash` (`erts/emulator/beam/atom.c`). A hashpjw variant over
/// the atom's stored name bytes.
///
/// DREAM stores atom names as UTF-8 (`erly_symbols::Atom::as_bytes`), which
/// matches OTP's internal UTF-8 atom storage. The "latin1 clutch" collapses
/// a 2-byte UTF-8 sequence for a codepoint in `U+0080 ..= U+00FF` (lead byte
/// `0xC2` or `0xC3`, i.e. `lead & 0xFE == 0xC2`, with an `0x80`-tagged
/// continuation) back into the single latin1 byte before hashing. Crucially,
/// OTP's `v` is a C `byte`, so the reconstructed value is truncated to 8
/// bits (`& 0xFF`); reproducing that truncation is what makes unicode atoms
/// hash exactly (verified against `'café'` -> 432201 on OTP-28).
pub(crate) fn atom_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    let mut i = 0;
    let n = name.len();
    while i < n {
        let mut v = name[i] as u32;
        let has_next = i + 1 < n;
        if has_next && (v & 0xFE) == 0xC2 && (name[i + 1] & 0xC0) == 0x80 {
            // latin1 clutch: collapse the 2-byte sequence, truncated to a byte.
            v = ((v << 6) | (name[i + 1] as u32 & 0x3F)) & 0xFF;
            i += 2;
        } else {
            i += 1;
        }
        h = (h << 4).wrapping_add(v);
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
            h ^= g;
        }
    }
    h
}

// ---------------------------------------------------------------------------
// Jenkins block_hash (for binaries)
// ---------------------------------------------------------------------------

const BLOCK_HASH_BYTES_PER_ITER: usize = 12;

/// OTP's `block_hash` (`erl_term_hashing.c`): the Jenkins lookup2 block hash
/// used for binaries. `initval` is the seed (`HCONST_13 + hash`).
fn block_hash(block: &[u8], initval: u32) -> u32 {
    let mut a = HCONST;
    let mut b = HCONST;
    let mut c = initval;

    let total = block.len();
    let no_in_loop = total % BLOCK_HASH_BYTES_PER_ITER;
    let loop_end = total - no_in_loop;

    let mut k = 0;
    while k < loop_end {
        a = a.wrapping_add(
            block[k] as u32
                + ((block[k + 1] as u32) << 8)
                + ((block[k + 2] as u32) << 16)
                + ((block[k + 3] as u32) << 24),
        );
        b = b.wrapping_add(
            block[k + 4] as u32
                + ((block[k + 5] as u32) << 8)
                + ((block[k + 6] as u32) << 16)
                + ((block[k + 7] as u32) << 24),
        );
        c = c.wrapping_add(
            block[k + 8] as u32
                + ((block[k + 9] as u32) << 8)
                + ((block[k + 10] as u32) << 16)
                + ((block[k + 11] as u32) << 24),
        );
        let (na, nb, nc) = mix(a, b, c);
        a = na;
        b = nb;
        c = nc;
        k += BLOCK_HASH_BYTES_PER_ITER;
    }

    // Final partial bytes. OTP folds `full_length` into c first, then the
    // remaining bytes via a fall-through switch (high index to low).
    let rem = &block[loop_end..];
    let len = rem.len();
    c = c.wrapping_add(total as u32);
    // Fall-through, mirroring the C `switch (len)`.
    if len >= 11 {
        c = c.wrapping_add((rem[10] as u32) << 24);
    }
    if len >= 10 {
        c = c.wrapping_add((rem[9] as u32) << 16);
    }
    if len >= 9 {
        c = c.wrapping_add((rem[8] as u32) << 8);
    }
    if len >= 8 {
        b = b.wrapping_add((rem[7] as u32) << 24);
    }
    if len >= 7 {
        b = b.wrapping_add((rem[6] as u32) << 16);
    }
    if len >= 6 {
        b = b.wrapping_add((rem[5] as u32) << 8);
    }
    if len >= 5 {
        b = b.wrapping_add(rem[4] as u32);
    }
    if len >= 4 {
        a = a.wrapping_add((rem[3] as u32) << 24);
    }
    if len >= 3 {
        a = a.wrapping_add((rem[2] as u32) << 16);
    }
    if len >= 2 {
        a = a.wrapping_add((rem[1] as u32) << 8);
    }
    if len >= 1 {
        a = a.wrapping_add(rem[0] as u32);
    }
    let (_, _, c) = mix(a, b, c);
    c
}

// ---------------------------------------------------------------------------
// make_hash2 traversal
// ---------------------------------------------------------------------------

/// A pending work item on the traversal stack.
///
/// Mirrors OTP's estack entries. `Term` items recurse; the `MapPair` and
/// `MapTail` sentinels drive the order-independent map fold.
enum Work {
    /// Hash this term next.
    Term(Term),
    /// OTP `HASH_MAP_PAIR`: fold the just-computed pair hash into the xor
    /// accumulator and reset `hash` to 0 for the next pair.
    MapPair,
    /// OTP `HASH_MAP_TAIL`: restore the saved outer `hash` / xor-accumulator
    /// and mix the fold back in with `HCONST_19`. Carries the saved values.
    MapTail { saved_hash: u32, saved_xor: u32 },
}

/// Classify an `i64` as an OTP small (in `MIN_SMALL ..= MAX_SMALL`).
#[inline]
fn is_otp_small(v: i64) -> bool {
    (MIN_SMALL..=MAX_SMALL).contains(&v)
}

/// OTP `IS_SSMALL28(x)`: does the value fit in a signed 28-bit small?
#[inline]
fn is_ssmall28(v: i64) -> bool {
    ((v >> 27).wrapping_add(1) as u64) < 2
}

/// Hash an OTP-small integer into `h`. OTP `_TAG_IMMED1_SMALL` arm.
fn hash_small_int(h: &mut Hasher, v: i64) {
    if !is_ssmall28(v) {
        not_ssmall28_hash(h, v);
    } else {
        h.sint32_hash(v as i32, HCONST);
    }
}

/// OTP `NOT_SSMALL28_HASH(SMALL)`: hash a small that does not fit in 28 bits
/// as two 32-bit halves of its magnitude.
fn not_ssmall28_hash(h: &mut Hasher, v: i64) {
    let (con, t): (u32, u64) = if v < 0 {
        (HCONST_10, (v as i128).unsigned_abs() as u64)
    } else {
        (HCONST_11, v as u64)
    };
    let x = (t & 0xffff_ffff) as u32;
    let y = (t >> 32) as u32;
    h.uint32_hash_2(x, y, con);
}

/// Hash a bignum (value outside the OTP small range) into `h`.
///
/// OTP walks the bignum's `ErtsDigit` array. On a 64-bit build (`D_EXP ==
/// 64`) each digit is a 64-bit word split into low/high 32-bit halves and
/// mixed with `HCONST_11` (non-negative) or `HCONST_10` (negative). We
/// reproduce the same little-endian 64-bit-digit decomposition from the
/// absolute value's limbs.
fn hash_bignum(h: &mut Hasher, value: &num_bigint::BigInt) {
    let neg = value.is_negative();
    let con = if neg { HCONST_10 } else { HCONST_11 };
    let magnitude = value.magnitude(); // BigUint of |value|

    // Little-endian 64-bit digits. `to_u64_digits` yields little-endian
    // limbs; an empty vec means zero (OTP hashes a single zero digit).
    let mut digits = magnitude.to_u64_digits();
    if digits.is_empty() {
        digits.push(0);
    }
    for d in digits {
        let x = (d & 0xffff_ffff) as u32;
        let y = (d >> 32) as u32;
        h.uint32_hash_2(x, y, con);
    }
}

/// Hash a float into `h`. OTP `FLOAT_SUBTAG` arm: positive-zero-normalise,
/// then mix the two 32-bit halves (little-endian word order: high half as
/// `Expr1`, low half as `Expr2`).
fn hash_float(h: &mut Hasher, f: f64) {
    let f = if f == 0.0 { 0.0 } else { f }; // collapse -0.0 to +0.0
    let bits = f.to_bits();
    let low = (bits & 0xffff_ffff) as u32;
    let high = (bits >> 32) as u32;
    // Little-endian (the common case): UINT32_HASH_2(fw[1], fw[0], HCONST_12).
    h.uint32_hash_2(high, low, HCONST_12);
}

/// Is this term a "byte" for the list string optimisation? OTP `is_byte`:
/// a small integer in `0 ..= 255`.
#[inline]
fn is_byte(t: &Term) -> bool {
    matches!(t.view(), ReprView::Int(v) if (0..=255).contains(&v))
}

/// Reductions charged per term node the `phash2` hash walk visits (K3 Gap B
/// residual). OTP charges `phash2` proportional to the make_hash2 traversal,
/// trapping via the YCF driver at a fixed iterations-per-reduction
/// (`erts/emulator/beam/utils.c` `trapping_make_hash2`). The exact OTP divisor
/// is buried in YCF-generated code; this value is calibrated so DREAM's
/// `process_info(reductions)` delta tracks OTP 29.0.1's *shape* (monotone in
/// deep term size, comparable magnitude) -- the reduction-cost-model contract
/// is matching yielding behaviour, not exact integers (section 3.2). A node
/// count below the divisor charges 0 extra (the flat base cost still applies),
/// matching OTP, where a small term charges the baseline 1.
const PHASH2_NODES_PER_REDUCTION: u32 = 32;

/// Compute the full 32-bit `make_hash2` of `term`. BEAM-exact. Thin wrapper over
/// [`make_hash2_counted`] for callers that do not need the node count (the
/// legacy `make_hash` map arm).
pub(crate) fn make_hash2(term: &Term) -> u32 {
    make_hash2_counted(term).0
}

/// Compute the full 32-bit `make_hash2` of `term` *and* the number of term
/// nodes the single traversal visited.
///
/// The node count is the post-hoc reduction-charge source for `phash2/1,2`
/// (K3 Gap B residual): OTP charges `phash2` proportional to the deep term
/// size via `BUMP_REDS(p, (init_reds - reds) / iterations_per_red)`, where the
/// decremented `reds` is the count of nodes the make_hash2 walk visited
/// (`erts/emulator/beam/utils.c` `erts_ycf_trap_driver` + the make_hash2
/// yielding loop). DREAM mirrors that by counting one node per `hash_one`
/// call here and letting the BIF body charge `count / divisor` post-hoc, so
/// the charge is derived from the work the hash walk *already* did -- no second
/// pre-dispatch walk of the term (the double-walk the cost DSL `len(argN)`
/// path would incur on a deeply nested term).
pub(crate) fn make_hash2_counted(term: &Term) -> (u32, u32) {
    let mut h = Hasher::new();
    // The map fold accumulator lives outside the per-term `hash`; OTP keeps
    // it in `hash_xor_pairs`. We thread it through the loop explicitly.
    let mut hash_xor_pairs: u32 = 0;
    let mut stack: Vec<Work> = Vec::new();
    let mut current = Some(term.clone());
    // One increment per node visited (every `hash_one` call). Saturates so a
    // pathologically large term cannot wrap the count.
    let mut nodes: u32 = 0;

    loop {
        // --- hash the current term (if any), pushing children ---
        if let Some(term) = current.take() {
            nodes = nodes.saturating_add(1);
            hash_one(&mut h, &mut hash_xor_pairs, &mut stack, term);
        }

        // --- hash2_common: pop the next work item ---
        loop {
            match stack.pop() {
                None => return (h.hash, nodes),
                Some(Work::Term(t)) => {
                    current = Some(t);
                    break;
                }
                Some(Work::MapTail {
                    saved_hash,
                    saved_xor,
                }) => {
                    // OTP HASH_MAP_TAIL: restore outer hash, mix fold in.
                    h.hash = saved_hash;
                    h.uint32_hash(hash_xor_pairs, HCONST_19);
                    hash_xor_pairs = saved_xor;
                    // Continue popping (no term to hash).
                }
                Some(Work::MapPair) => {
                    // OTP HASH_MAP_PAIR: fold the pair hash, reset for next.
                    hash_xor_pairs ^= h.hash;
                    h.hash = 0;
                    // Continue popping.
                }
            }
        }
    }
}

/// Hash a single term node, pushing any children onto `stack` for the
/// `hash2_common` loop to process. Does not itself recurse.
fn hash_one(h: &mut Hasher, hash_xor_pairs: &mut u32, stack: &mut Vec<Work>, term: Term) {
    match term.into_repr_owned() {
        ReprOwned::Int(v) => {
            if is_otp_small(v) {
                hash_small_int(h, v);
            } else {
                // Outside OTP's small range: hashes as a bignum.
                hash_bignum(h, &num_bigint::BigInt::from(v));
            }
        }
        ReprOwned::BigInt(ref b) => {
            // A BigInt whose value happens to fit OTP's small range hashes
            // as a small; classify by value, not by Repr variant.
            if let Ok(v) = i64::try_from(b)
                && is_otp_small(v)
            {
                hash_small_int(h, v);
                return;
            }
            hash_bignum(h, b);
        }
        ReprOwned::Float(f) => hash_float(h, f),
        ReprOwned::Atom(a) => {
            let ah = atom_hash(a.atom().as_bytes());
            if h.hash == 0 {
                h.hash = ah;
            } else {
                h.uint32_hash(ah, HCONST_3);
            }
        }
        ReprOwned::Nil => {
            if h.hash == 0 {
                h.hash = NIL_SEED;
            } else {
                h.uint32_hash(NIL_DEF, HCONST_2);
            }
        }
        ReprOwned::Pid(p) => {
            // Only the pid number (id) is hashed; serial is not.
            h.uint32_hash(p.inner().id(), HCONST_5);
        }
        ReprOwned::Port(p) => {
            let number = p.inner().id();
            let low = (number & 0xffff_ffff) as u32;
            let high = (number >> 32) as u32;
            h.uint32_hash_2(low, high, HCONST_6);
        }
        ReprOwned::Ref(r) => {
            // Only the first id word is hashed.
            let first = r.inner().ids().first().copied().unwrap_or(0);
            h.uint32_hash(first, HCONST_7);
        }
        ReprOwned::Tuple(elems) => {
            let arity = elems.len() as u32;
            h.uint32_hash(arity, HCONST_9);
            // Push elements so they are popped in index order (elem[0] first).
            for e in elems.into_iter().rev() {
                stack.push(Work::Term(e));
            }
        }
        ReprOwned::Cons(cell_h, cell_t) => {
            hash_list(h, stack, Term::cons(cell_h, cell_t));
        }
        ReprOwned::Map(sm) => {
            let size = sm.len() as u32;
            h.uint32_hash(size, HCONST_16);
            if size == 0 {
                return;
            }
            let saved_hash = h.hash;
            let saved_xor = *hash_xor_pairs;
            stack.push(Work::MapTail {
                saved_hash,
                saved_xor,
            });
            h.hash = 0;
            *hash_xor_pairs = 0;
            // xor fold: order-independent; iterate in any order.
            for (k, v) in sm.as_slice().iter().rev().cloned() {
                stack.push(Work::MapPair);
                stack.push(Work::Term(v));
                stack.push(Work::Term(k));
            }
        }
        ReprOwned::HamtMap(hamt) => {
            let size = hamt.len() as u32;
            h.uint32_hash(size, HCONST_16);
            if size == 0 {
                return;
            }
            let saved_hash = h.hash;
            let saved_xor = *hash_xor_pairs;
            stack.push(Work::MapTail {
                saved_hash,
                saved_xor,
            });
            h.hash = 0;
            *hash_xor_pairs = 0;
            // xor fold: order-independent; iterate HAMT in any order.
            for (k, v) in hamt.iter() {
                stack.push(Work::MapPair);
                stack.push(Work::Term(v.clone()));
                stack.push(Work::Term(k.clone()));
            }
        }
        ReprOwned::Binary(bytes) => {
            let con = HCONST_13.wrapping_add(h.hash);
            if bytes.is_empty() {
                h.hash = con;
            } else {
                h.hash = block_hash(&bytes, con);
                // DREAM binaries are byte-aligned with no tail bits at v0.4,
                // so the HCONST_15 trailing-bits step never applies.
                let _ = HCONST_15;
            }
        }
        ReprOwned::BitBinary(bb) => {
            // OTP `make_hash2` bitstring path (`erl_term_hashing.c` ~line 1270):
            // hash the full bytes with `block_hash`, then -- if there is a
            // sub-byte tail -- fold `(tail_bits, last_byte >> (8 - tail_bits))`
            // with HCONST_15. `to_canonical_bytes` returns the bits normalised
            // to offset 0 (OTP's `bitoffs == 0` case), so the byte buffer and
            // tail align with OTP's storage layout. The byte count is truncated
            // to 32 bits for compatibility with older OTP, matching the
            // `BYTE_SIZE(size) & 0xFFFFFFFF` in OTP.
            //
            // No sub-byte BitBinary exists as of bit-binary chunk 1 (canonical-
            // repr invariant), so this arm is currently unreachable; it is
            // implemented bit-accurately now so the value is correct the moment
            // chunks 2-3 construct sub-byte bitstrings (avoiding a silent
            // divergence window before the BIF-surface chunk).
            let (bytes, tail_bits) = bb.to_canonical_bytes();
            let full_len = (bb.bit_len() / 8) as usize & 0xFFFF_FFFF;
            let con = HCONST_13.wrapping_add(h.hash);
            if full_len == 0 && tail_bits == 0 {
                h.hash = con;
            } else {
                // block_hash over the full bytes (excludes the tail byte).
                h.hash = block_hash(&bytes[..full_len], con);
                if tail_bits > 0 {
                    let last = bytes[full_len] >> (8 - tail_bits);
                    h.uint32_hash_2(u32::from(tail_bits), u32::from(last), HCONST_15);
                }
            }
        }
        ReprOwned::Fun(closure) => {
            use dreamvm_term::FunKind;
            match closure.kind {
                FunKind::Local => {
                    // OTP `make_hash2_helper` FUN_SUBTAG, local-fun path:
                    //   UINT32_HASH_2(num_free, atom_hash(module), HCONST)
                    //   UINT32_HASH_2(index, old_uniq, HCONST)
                    //   ... then env elements (pushed in reverse, last first)
                    let num_free = closure.env.len() as u32;
                    let mod_ah = atom_hash(closure.module.atom().as_bytes());
                    h.uint32_hash_2(num_free, mod_ah, HCONST);
                    h.uint32_hash_2(closure.index, closure.old_uniq, HCONST);
                    // Push env elements so they are hashed last..first (env[0] last).
                    // OTP pushes env[0..num_free-2] onto the estack then recurses
                    // into env[num_free-1]. We mirror by pushing in reverse order.
                    for e in closure.env.iter().rev() {
                        stack.push(Work::Term(e.clone()));
                    }
                }
                FunKind::External => {
                    // OTP `make_hash2_helper` FUN_SUBTAG, external-fun path:
                    //   UINT32_HASH_2(arity, atom_hash(module), HCONST)
                    //   UINT32_HASH(atom_hash(function), HCONST_14)
                    let mod_ah = atom_hash(closure.module.atom().as_bytes());
                    h.uint32_hash_2(closure.arity, mod_ah, HCONST);
                    let fun_ah = atom_hash(closure.function.atom().as_bytes());
                    h.uint32_hash(fun_ah, HCONST_14);
                }
            }
        }
        ReprOwned::Resource(r) => {
            // Resources are a DREAM additive extension (OTP has no equivalent
            // value-hashable resource type in `make_hash2`). The previous
            // stub hashed a stable zero word, which meant every resource
            // collided in `phash2` -- a `HashMap` keyed on `phash2(Resource)`
            // would degrade to O(n) per insert. We now hash the underlying
            // `Arc` pointer, which is identity-stable for the lifetime of
            // the resource and distinct between independent allocations.
            // Two clones of the same `ResourceRef` still hash equal
            // (same `Arc::as_ptr`), matching the `Repr::Resource` `Eq` /
            // `Hash` impls based on `Arc::ptr_eq`.
            //
            // BEAM-compat: OTP's `phash2` raises for opaque NIF resources,
            // so any consumer here is by definition DREAM-specific.
            let ptr = r.as_ptr() as usize as u64;
            h.uint32_hash((ptr & 0xFFFF_FFFF) as u32, HCONST);
            h.uint32_hash((ptr >> 32) as u32, HCONST_14);
        }
        ReprOwned::NativeRecord(rec) => {
            // Native records (OTP 29 typed records). OTP-wire-faithful, matching
            // `make_hash2_helper`'s `RECORD_SUBTAG` arm (erl_term_hashing.c:1082):
            //
            //   UINT32_HASH_2(field_count, def_hash_val, HCONST_23);
            //   for i = arity-1 .. 0: hash instance->values[i]  (storage order)
            //
            // `def_hash_val` is the record DEFINITION's own `make_hash2`, folded
            // in as a pre-computed word. OTP builds it (erl_record.c:729 +
            // records_create_4:729) as `make_hash2` of a synthetic tuple laid out
            // over the `ErtsRecordDefinition` struct starting at its `hash` slot
            // (erl_record.h): `{module, name, is_exported, key0, .., key_{n-1}}`,
            // arity `3 + field_count`, with the KEYS in DEFINITION order (the
            // struct comment: "During calculation of the hash, the keys are in
            // definition order"). DREAM stores `rec.fields` in definition order,
            // so the key order here is already correct.
            //
            // The instance VALUES, by contrast, are hashed in OTP's internal
            // storage order, which is atom-term-sorted key order (records_create
            // stores `vs[i] = fields[i].value` after the `record_compare` qsort,
            // erl_record.c:763). DREAM stores definition order, so the values are
            // sorted by field-name atom for the value-hashing step. `is_exported`
            // is folded as the atom `true` / `false`, matching OTP's `am_true` /
            // `am_false` def-tuple element.
            let field_count = rec.fields.len() as u32;

            let mut def_elems: Vec<Term> = Vec::with_capacity(3 + rec.fields.len());
            def_elems.push(Term::atom_indexed(rec.module.clone()));
            def_elems.push(Term::atom_indexed(rec.name.clone()));
            def_elems.push(Term::atom(erly_symbols::Atom::known(if rec.is_exported {
                "true"
            } else {
                "false"
            })));
            for (k, _) in &rec.fields {
                def_elems.push(Term::atom_indexed(k.clone()));
            }
            let def_hash_val = make_hash2(&Term::tuple(def_elems));

            h.uint32_hash_2(field_count, def_hash_val, HCONST_23);
            if field_count == 0 {
                return;
            }

            // Values in atom-term-sorted key order (OTP instance storage order).
            let mut sorted: Vec<(AtomIndex, Term)> = rec.fields;
            sorted.sort_by(|(a, _), (b, _)| a.atom().as_bytes().cmp(b.atom().as_bytes()));
            for (_, v) in sorted.into_iter().rev() {
                stack.push(Work::Term(v));
            }
        }
        ReprOwned::NonValue | ReprOwned::MatchContext(_) => {
            // NON_VALUE and a binary match context are internal sentinels,
            // never user terms; if one reaches here it is a dispatch bug. Hash
            // deterministically rather than panic inside a BIF body.
            h.uint32_hash(0, HCONST);
        }
    }
}

/// Hash a list (cons chain) with OTP's string optimisation.
///
/// OTP accumulates runs of byte-valued elements (small ints 0..255) four at
/// a time, mixing the packed `sh` word with `HCONST_4`. A non-byte element
/// breaks the run: its CAR recurses and its CDR is pushed for later. The
/// improper or proper tail is then hashed by the common loop.
fn hash_list(h: &mut Hasher, stack: &mut Vec<Work>, list: Term) {
    let mut sh: u32 = 0;
    let mut c: u32 = 0;
    let mut current = list;

    loop {
        // `current` is a cons cell here.
        let (head, tail) = match current.into_repr_owned() {
            ReprOwned::Cons(cell_h, cell_t) => (cell_h, cell_t),
            other => {
                // Not a list anymore: this is the (improper or nil) tail.
                // Flush any partial byte run, then hand the tail to the common loop.
                if c > 0 {
                    h.uint32_hash(sh, HCONST_4);
                }
                stack.push(Work::Term(Term::from_repr_owned(other)));
                return;
            }
        };

        if is_byte(&head) {
            // Framework invariant, not user-reachable: `is_byte` returned true
            // immediately above, which matches `ReprView::Int(0..=255)`. The
            // `else` is dead by construction; a hit here is a DREAM bug.
            let ReprView::Int(b) = head.view() else {
                unreachable!("is_byte guaranteed ReprView::Int(0..=255)")
            };
            sh = (sh << 8).wrapping_add(b as u32);
            if c == 3 {
                h.uint32_hash(sh, HCONST_4);
                c = 0;
                sh = 0;
            } else {
                c += 1;
            }
            // Advance to the tail; if it is not a cons, break out and hash it.
            if matches!(tail.view(), ReprView::Cons(_, _)) {
                current = tail;
                continue;
            }
            // Tail is not a list: flush and hand off.
            if c > 0 {
                h.uint32_hash(sh, HCONST_4);
            }
            stack.push(Work::Term(tail));
            return;
        }

        // Non-byte head: flush the run, recurse into head, push tail.
        if c > 0 {
            h.uint32_hash(sh, HCONST_4);
        }
        stack.push(Work::Term(tail));
        stack.push(Work::Term(head));
        return;
    }
}

// ---------------------------------------------------------------------------
// erlang:phash2/1
// ---------------------------------------------------------------------------

/// `erlang:phash2/1` -- portable hash masked to `0 .. 2^27 - 1`.
///
/// OTP source: `bif.c` `phash2_1`: `make_small(make_hash2(T) & ((1<<27)-1))`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "phash2", arity = 1, cost = 1)]
pub fn bif_phash2_1(term: Term) -> Result<Term, Exception> {
    let (hash, nodes) = make_hash2_counted(&term);
    dreamvm_error::extra_reductions::charge_extra_reductions(nodes / PHASH2_NODES_PER_REDUCTION);
    Ok(Term::from((hash & ((1u32 << 27) - 1)) as i64))
}

// ---------------------------------------------------------------------------
// erlang:phash2/2
// ---------------------------------------------------------------------------

/// `erlang:phash2/2` -- portable hash reduced modulo `Range`.
///
/// `Range` must be an integer in `1 .. 2^32`. The special case
/// `Range == 2^32` returns the full 32-bit hash. Returns `0 .. Range - 1`.
///
/// OTP source: `bif.c` `phash2_2`: rejects `Range == 0`, `Range >= 2^32`
/// (except the `2^32` special case), and non-integers with `badarg`; then
/// `final_hash = hash % range` (range 0 meaning the full 2^32).
#[dreamvm_bif_macro::bif(module = "erlang", name = "phash2", arity = 2, cost = 1)]
pub fn bif_phash2_2(term: Term, range: Term) -> Result<Term, Exception> {
    // Decode Range. Accept a non-negative integer in 1 ..= 2^32.
    // 2^32 is the documented special case meaning "no modulus" (full hash).
    let range_u: u64 = match range.view() {
        ReprView::Int(v) if v >= 1 => v as u64,
        ReprView::BigInt(b) => match u64::try_from(b) {
            Ok(u) if u >= 1 => u,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Reject Range > 2^32 (OTP: ((u >> 16) >> 16) != 0 unless it equals 2^32).
    if range_u > (1u64 << 32) {
        return Err(Exception::badarg_no_interner());
    }

    let (hash, nodes) = make_hash2_counted(&term);
    dreamvm_error::extra_reductions::charge_extra_reductions(nodes / PHASH2_NODES_PER_REDUCTION);
    let final_hash: u64 = if range_u == (1u64 << 32) {
        // Special case: full 32-bit hash, no modulus.
        hash as u64
    } else {
        (hash as u64) % range_u
    };
    Ok(Term::from(final_hash as i64))
}

// ---------------------------------------------------------------------------
// Rust-callable phash2 (v0.8 B6 term services)
// ---------------------------------------------------------------------------
//
// OTP's portable hash is identical across nodes, architectures, and OTP
// versions -- unlike Rust's default hasher, which is seed-randomised by design.
// Exposing it as a plain Rust function lets native code join the SAME
// consistent-hash / sharding ring as the BEAM half of the cluster,
// byte-identically. These wrap the exact `make_hash2` core the BIFs use, so a
// Rust caller and `erlang:phash2` on the same term always agree; the only
// difference from the BIF is that a Rust caller is not a BEAM process, so no
// reductions are charged.

/// `erlang:phash2/1` as a Rust-callable service: the portable 32-bit
/// `make_hash2` masked to `0 .. 2^27 - 1`. Byte-identical to the BIF.
///
/// A caller holding an [`dreamvm_term::OffHeapTerm`] (the design's `OwnedTerm`)
/// passes it directly -- it derefs to `&Term`.
pub fn phash2(term: &Term) -> u32 {
    make_hash2(term) & ((1u32 << 27) - 1)
}

/// `erlang:phash2/2` as a Rust-callable service: the portable hash reduced
/// modulo `range`. `range` must be in `1 ..= 2^32`; the special value `2^32`
/// returns the full unreduced 32-bit hash. Returns `None` for an out-of-range
/// `range` (`0` or `> 2^32`), which the BIF surfaces as `badarg`.
pub fn phash2_range(term: &Term, range: u64) -> Option<u32> {
    if range == 0 || range > (1u64 << 32) {
        return None;
    }
    let hash = make_hash2(term);
    Some(if range == (1u64 << 32) {
        hash
    } else {
        (u64::from(hash) % range) as u32
    })
}

#[cfg(test)]
mod service_tests {
    use super::*;
    use dreamvm_error::NativeOutcome;

    /// The Rust-callable `phash2` must be byte-identical to the `erlang:phash2/1`
    /// BIF (which is itself pinned to OTP 29.0.1 in `tests/phash2_oracle.rs`), so
    /// a native hash-ring participant lands in the same bucket as the BEAM half.
    #[test]
    fn service_phash2_matches_the_bif() {
        let terms = [
            Term::from(0i64),
            Term::from(-3i64),
            Term::from(1_000_000i64),
            Term::float(2.5),
            Term::atom(erly_symbols::Atom::from_utf8(b"hello").unwrap()),
            Term::nil(),
            Term::tuple(vec![Term::from(1i64), Term::from(2i64)]),
            Term::binary(vec![1, 2, 3, 255, 0]),
        ];
        let bif1 = crate::BIF_REGISTRY
            .iter()
            .find(|b| b.module == "erlang" && b.function == "phash2" && b.arity == 1)
            .expect("phash2/1 registered");
        for t in &terms {
            let NativeOutcome::Return(v) = (bif1.func)(std::slice::from_ref(t)) else {
                panic!("phash2/1 did not return a value");
            };
            let ReprView::Int(bif_hash) = v.view() else {
                panic!("phash2/1 returned non-int");
            };
            assert_eq!(
                i64::from(phash2(t)),
                bif_hash,
                "Rust phash2 must equal the BIF for {t:?}"
            );
        }
    }

    /// `phash2_range` honours the `2^32` full-hash special case and rejects
    /// out-of-range `range` (the BIF's `badarg`).
    #[test]
    fn service_phash2_range_special_cases() {
        let t = Term::from(42i64);
        assert_eq!(phash2_range(&t, 1u64 << 32), Some(make_hash2(&t)));
        assert_eq!(phash2_range(&t, 1), Some(0));
        assert_eq!(phash2_range(&t, 0), None);
        assert_eq!(phash2_range(&t, (1u64 << 32) + 1), None);
    }
}

// ===========================================================================
// erlang:phash/2 -- the LEGACY portable hash (`make_hash`)
// ===========================================================================
//
// `erlang:phash/2` is the deprecated-but-still-present sibling of `phash2/2`.
// It is backed by OTP's `make_hash` (NOT `make_hash2`): a distinct, frozen
// algorithm with its own per-type "FUNNY_NUMBER" constants. `dict` and `sets`
// use it for bucket placement (`dict:get_slot/2 -> erlang:phash(Key, Slots)`),
// so the value must match C BEAM bit-for-bit. OTP sources:
//   - `erts/emulator/beam/erl_term_hashing.c` `make_hash` (the algorithm)
//   - `erts/emulator/beam/bif.c` `phash_2` (the BIF wrapper + range handling)
//
// `make_hash` is documented in `erl_term_hashing.c`:
//   H = H*C + X  (mod 2^32)
// where C is one of the FUNNY_NUMBER primes (each just above 2^28) chosen per
// term type, and X is each byte / sub-word of the value. All arithmetic is on
// `Uint32` and wraps mod 2^32.

/// `make_hash` per-type constants. Transcribed verbatim from OTP
/// `erl_term_hashing.c` (`#define FUNNY_NUMBER1 ..15`). "Some prime numbers
/// just above 2^28."
const FUNNY_NUMBER1: u32 = 268_440_163;
const FUNNY_NUMBER2: u32 = 268_439_161;
const FUNNY_NUMBER3: u32 = 268_435_459;
const FUNNY_NUMBER4: u32 = 268_436_141;
const FUNNY_NUMBER5: u32 = 268_438_633;
const FUNNY_NUMBER6: u32 = 268_437_017;
const FUNNY_NUMBER9: u32 = 268_439_627;
const FUNNY_NUMBER10: u32 = 268_440_479;
const FUNNY_NUMBER12: u32 = 268_440_581;
const FUNNY_NUMBER13: u32 = 268_440_593;
const FUNNY_NUMBER14: u32 = 268_440_611;

/// The `make_hash` running accumulator. A single wrapping `u32`, exactly like
/// OTP's `hash` word.
struct LegacyHasher {
    hash: u32,
}

impl LegacyHasher {
    #[inline]
    fn new() -> Self {
        Self { hash: 0 }
    }

    /// OTP `UINT32_HASH_STEP(Expr, Prime1)`: fold a 32-bit value in bytewise,
    /// least-significant byte first, mixing with `prime` after every byte.
    /// The final byte is `x >> 24` (the full top byte). All wrapping.
    #[inline]
    fn uint32_hash_step(&mut self, x: u32, prime: u32) {
        let mut h = self.hash;
        h = h.wrapping_mul(prime).wrapping_add(x & 0xFF);
        h = h.wrapping_mul(prime).wrapping_add((x >> 8) & 0xFF);
        h = h.wrapping_mul(prime).wrapping_add((x >> 16) & 0xFF);
        h = h.wrapping_mul(prime).wrapping_add(x >> 24);
        self.hash = h;
    }

    /// OTP `UINT32_HASH_RET(Expr, Prime1, Prime2)`: a `UINT32_HASH_STEP`
    /// followed by `hash *= Prime2`.
    #[inline]
    fn uint32_hash_ret(&mut self, x: u32, prime1: u32, prime2: u32) {
        self.uint32_hash_step(x, prime1);
        self.hash = self.hash.wrapping_mul(prime2);
    }
}

/// A pending node for the legacy `make_hash` traversal stack.
///
/// OTP threads the tuple/list arity and the list-CDR post-step through its
/// WSTACK; we model the same control flow with explicit work items.
enum LegacyWork {
    /// Hash this term next.
    Term(Term),
    /// OTP `MAKE_HASH_TUPLE_OP`: after all elements, fold the tuple arity:
    /// `hash = hash*FUNNY_NUMBER9 + arity`.
    TupleArity(u32),
    /// OTP `MAKE_HASH_CDR_PRE_OP`: process the CDR of a list whose CAR was a
    /// non-byte. If the CDR is itself a list, continue the list traversal
    /// (no post-op yet); otherwise push a `ListPost` and hash the improper /
    /// nil tail. Carries the CDR term.
    CdrPre(Term),
    /// OTP `MAKE_HASH_CDR_POST_OP`: the final (non-list) list tail has been
    /// hashed; finalise the whole list with `hash *= FUNNY_NUMBER8`. Fires
    /// exactly once per top-level list, at the very end of the chain.
    ListPost,
}

/// OTP `FUNNY_NUMBER8`, used only by the list post-op. Inlined as a const so
/// the `ListPost` arm reads clearly.
const FUNNY_NUMBER8: u32 = 268_437_511;

/// `is_byte` for the legacy list string optimisation: a small integer in
/// `0 ..= 255`. Identical predicate to the `phash2` `is_byte`.
#[inline]
fn legacy_is_byte(t: &Term) -> bool {
    matches!(t.view(), ReprView::Int(v) if (0..=255).contains(&v))
}

/// Compute OTP's legacy `make_hash` of `term` as a `u32`. BEAM-exact.
///
/// OTP source: `erl_term_hashing.c` `make_hash`. All arithmetic is `Uint32`
/// and wraps mod 2^32.
fn make_hash(term: &Term) -> u32 {
    let mut h = LegacyHasher::new();
    let mut stack: Vec<LegacyWork> = Vec::new();
    let mut current = Some(term.clone());

    loop {
        if let Some(t) = current.take() {
            make_hash_one(&mut h, &mut stack, t);
        }
        match stack.pop() {
            None => return h.hash,
            Some(LegacyWork::Term(t)) => current = Some(t),
            Some(LegacyWork::TupleArity(arity)) => {
                // OTP: hash = hash*FUNNY_NUMBER9 + arity.
                h.hash = h.hash.wrapping_mul(FUNNY_NUMBER9).wrapping_add(arity);
            }
            Some(LegacyWork::CdrPre(cdr)) => {
                // OTP MAKE_HASH_CDR_PRE_OP: if the CDR is a list, continue the
                // list traversal (the post-op is deferred to the chain's end);
                // otherwise push ListPost and hash the improper/nil tail.
                if matches!(cdr.view(), ReprView::Cons(_, _)) {
                    make_hash_list(&mut h, &mut stack, cdr);
                } else {
                    stack.push(LegacyWork::ListPost);
                    current = Some(cdr);
                }
            }
            Some(LegacyWork::ListPost) => {
                // OTP MAKE_HASH_CDR_POST_OP: hash *= FUNNY_NUMBER8.
                h.hash = h.hash.wrapping_mul(FUNNY_NUMBER8);
            }
        }
    }
}

/// Hash a single term node for `make_hash`, pushing children for the common
/// loop. Does not recurse.
fn make_hash_one(h: &mut LegacyHasher, stack: &mut Vec<LegacyWork>, term: Term) {
    match term.into_repr_owned() {
        ReprOwned::Nil => {
            // OTP NIL_DEF: hash = hash*FUNNY_NUMBER3 + 1.
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER3).wrapping_add(1);
        }
        ReprOwned::Atom(a) => {
            // OTP ATOM_DEF: hash = hash*FUNNY_NUMBER1 + atom_hvalue.
            // The atom's stored `hvalue` is OTP's `atom_hash` of its name.
            let av = atom_hash(a.atom().as_bytes());
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(av);
        }
        ReprOwned::Int(v) => {
            if is_otp_small(v) {
                make_hash_small(h, v);
            } else {
                make_hash_bignum(h, &num_bigint::BigInt::from(v));
            }
        }
        ReprOwned::BigInt(ref b) => {
            // Classify by value: a BigInt that fits OTP's small range hashes
            // as a small (OTP comment: "Note that this is the exact same thing
            // as the hashing of smalls").
            if let Ok(v) = i64::try_from(b)
                && is_otp_small(v)
            {
                make_hash_small(h, v);
                return;
            }
            make_hash_bignum(h, b);
        }
        ReprOwned::Float(f) => {
            // OTP FLOAT_DEF: positive-zero-normalise, then
            // hash = hash*FUNNY_NUMBER6 + (fw[0] ^ fw[1]).
            let f = if f == 0.0 { 0.0 } else { f };
            let bits = f.to_bits();
            let low = (bits & 0xffff_ffff) as u32;
            let high = (bits >> 32) as u32;
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER6).wrapping_add(low ^ high);
        }
        ReprOwned::Pid(p) => {
            // OTP PID_DEF: UINT32_HASH_RET(pid_number, FUNNY_NUMBER5, FUNNY_NUMBER6).
            // Only the (15-bit) pid number is hashed; serial is not.
            h.uint32_hash_ret(p.inner().id(), FUNNY_NUMBER5, FUNNY_NUMBER6);
        }
        ReprOwned::Port(p) => {
            // OTP PORT_DEF: split the 64-bit port number; mix the high word
            // (if nonzero) with FUNNY_NUMBER11, then
            // UINT32_HASH_RET(low, FUNNY_NUMBER9, FUNNY_NUMBER10).
            let number = p.inner().id();
            let low = (number & 0xffff_ffff) as u32;
            let high = (number >> 32) as u32;
            if high != 0 {
                // FUNNY_NUMBER11 = 268440577 (inlined; only used here).
                h.uint32_hash_step(high, 268_440_577);
            }
            h.uint32_hash_ret(low, FUNNY_NUMBER9, FUNNY_NUMBER10);
        }
        ReprOwned::Ref(r) => {
            // OTP REF_DEF: UINT32_HASH_RET(ref_numbers[0], FUNNY_NUMBER9,
            // FUNNY_NUMBER10). Only the least-significant id word is hashed.
            let first = r.inner().ids().first().copied().unwrap_or(0);
            h.uint32_hash_ret(first, FUNNY_NUMBER9, FUNNY_NUMBER10);
        }
        ReprOwned::Tuple(elems) => {
            // OTP TUPLE_DEF: hash all elements, then fold the arity with
            // FUNNY_NUMBER9 (TupleArity post-op).
            let arity = elems.len() as u32;
            stack.push(LegacyWork::TupleArity(arity));
            // Elements are popped in index order (elem[0] first).
            for e in elems.into_iter().rev() {
                stack.push(LegacyWork::Term(e));
            }
        }
        ReprOwned::Cons(cell_h, cell_t) => {
            make_hash_list(h, stack, Term::cons(cell_h, cell_t));
        }
        ReprOwned::Binary(bytes) => {
            // OTP BITSTRING_DEF (byte-aligned): hash every byte with
            // FUNNY_NUMBER1, then hash = hash*FUNNY_NUMBER4 + bytesize.
            for b in bytes.iter() {
                h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(*b as u32);
            }
            h.hash = h
                .hash
                .wrapping_mul(FUNNY_NUMBER4)
                .wrapping_add(bytes.len() as u32);
        }
        ReprOwned::BitBinary(bb) => {
            // OTP `hash_binary_bytes`: hash full bytes with FUNNY_NUMBER1; if a
            // sub-byte tail exists, fold it as
            //   hash = (hash*FUNNY_NUMBER1 + (last >> (8 - tail))) * FUNNY_NUMBER12
            //          + tail_bits
            // then finalise with hash = hash*FUNNY_NUMBER4 + bytesize.
            // `to_canonical_bytes` normalises to offset 0 (OTP `bitoffs == 0`).
            let (bytes, tail_bits) = bb.to_canonical_bytes();
            let full_len = (bb.bit_len() / 8) as usize;
            for &b in &bytes[..full_len] {
                h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(b as u32);
            }
            if tail_bits > 0 {
                let last = (bytes[full_len] >> (8 - tail_bits)) as u32;
                h.hash = h
                    .hash
                    .wrapping_mul(FUNNY_NUMBER1)
                    .wrapping_add(last)
                    .wrapping_mul(FUNNY_NUMBER12)
                    .wrapping_add(tail_bits as u32);
            }
            // OTP `hash_binary_bytes` finaliser: bytesize is BYTE_SIZE(size),
            // which rounds the bit length UP to whole bytes.
            let bytesize = bb.bit_len().div_ceil(8) as u32;
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER4).wrapping_add(bytesize);
        }
        ReprOwned::Map(sm) => {
            // OTP MAP_DEF: hash = hash*FUNNY_NUMBER13 + FUNNY_NUMBER14 +
            // make_hash2(map). The legacy hash defers to the portable hash for
            // maps (OTP `erl_term_hashing.c` MAP_DEF arm).
            let h2 = make_hash2(&Term::from_repr_owned(ReprOwned::Map(sm)));
            h.hash = h
                .hash
                .wrapping_mul(FUNNY_NUMBER13)
                .wrapping_add(FUNNY_NUMBER14)
                .wrapping_add(h2);
        }
        ReprOwned::HamtMap(hamt) => {
            let h2 = make_hash2(&Term::from_repr_owned(ReprOwned::HamtMap(hamt)));
            h.hash = h
                .hash
                .wrapping_mul(FUNNY_NUMBER13)
                .wrapping_add(FUNNY_NUMBER14)
                .wrapping_add(h2);
        }
        ReprOwned::Fun(closure) => {
            // OTP FUN_DEF. Local funs and external funs differ; mirror the
            // `make_hash` FUN_DEF arm exactly (FUNNY_NUMBER10/11 + atom hvalues).
            use dreamvm_term::FunKind;
            match closure.kind {
                FunKind::Local => {
                    let num_free = closure.env.len() as u32;
                    let mod_av = atom_hash(closure.module.atom().as_bytes());
                    // hash = hash*FUNNY_NUMBER10 + num_free
                    h.hash = h.hash.wrapping_mul(FUNNY_NUMBER10).wrapping_add(num_free);
                    // hash = hash*FUNNY_NUMBER1 + module_hvalue
                    h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(mod_av);
                    // hash = hash*FUNNY_NUMBER2 + index
                    h.hash = h
                        .hash
                        .wrapping_mul(FUNNY_NUMBER2)
                        .wrapping_add(closure.index);
                    // hash = hash*FUNNY_NUMBER2 + old_uniq
                    h.hash = h
                        .hash
                        .wrapping_mul(FUNNY_NUMBER2)
                        .wrapping_add(closure.old_uniq);
                    // Then hash each free variable (env[0] first).
                    for e in closure.env.into_iter().rev() {
                        stack.push(LegacyWork::Term(e));
                    }
                }
                FunKind::External => {
                    // hash = hash*FUNNY_NUMBER11 + arity
                    // FUNNY_NUMBER11 = 268440577 (inlined; shared with the port high-word).
                    h.hash = h.hash.wrapping_mul(268_440_577).wrapping_add(closure.arity);
                    let mod_av = atom_hash(closure.module.atom().as_bytes());
                    h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(mod_av);
                    let fun_av = atom_hash(closure.function.atom().as_bytes());
                    h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(fun_av);
                }
            }
        }
        ReprOwned::Resource(r) => {
            // Resources are a DREAM additive extension; OTP `make_hash` has no
            // resource arm (a NIF resource is not a `phash`-able value in C
            // BEAM). Hash the identity pointer deterministically, matching the
            // `phash2` resource policy so the two agree on additive terms.
            let ptr = r.as_ptr() as usize as u64;
            h.uint32_hash_step((ptr & 0xffff_ffff) as u32, FUNNY_NUMBER5);
            h.uint32_hash_step((ptr >> 32) as u32, FUNNY_NUMBER6);
        }
        ReprOwned::NativeRecord(rec) => {
            // Native records (OTP 29 typed records) -- legacy `make_hash`.
            // Deterministic-but-not-OTP-faithful, consistent with the `phash2`
            // record arm and `Term`'s `Hash`/`Eq`. See that arm's note.
            let mod_av = atom_hash(rec.module.atom().as_bytes());
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(mod_av);
            let name_av = atom_hash(rec.name.atom().as_bytes());
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(name_av);
            for (k, _) in &rec.fields {
                let kav = atom_hash(k.atom().as_bytes());
                h.hash = h.hash.wrapping_mul(FUNNY_NUMBER1).wrapping_add(kav);
            }
            for (_, v) in rec.fields.into_iter().rev() {
                stack.push(LegacyWork::Term(v));
            }
        }
        ReprOwned::NonValue | ReprOwned::MatchContext(_) => {
            // Internal sentinels, never user terms. Hash deterministically
            // rather than panic inside a BIF body.
            h.uint32_hash_step(0, FUNNY_NUMBER1);
        }
    }
}

/// OTP `make_hash` SMALL_DEF arm. Hash the magnitude bytewise with
/// FUNNY_NUMBER2 (two 32-bit halves on 64-bit), then multiply by FUNNY_NUMBER3
/// (non-negative) or FUNNY_NUMBER4 (negative).
fn make_hash_small(h: &mut LegacyHasher, v: i64) {
    let mag: u64 = v.unsigned_abs();
    h.uint32_hash_step((mag & 0xffff_ffff) as u32, FUNNY_NUMBER2);
    // OTP (ARCH_64): if (y2 >> 32) hash the high word too.
    if (mag >> 32) != 0 {
        h.uint32_hash_step((mag >> 32) as u32, FUNNY_NUMBER2);
    }
    h.hash = h
        .hash
        .wrapping_mul(if v < 0 { FUNNY_NUMBER4 } else { FUNNY_NUMBER3 });
}

/// OTP `make_hash` BIG_DEF arm. Walk the bignum's `ErtsDigit` array
/// little-endian, byte by byte, mixing each byte with FUNNY_NUMBER2; then
/// multiply by FUNNY_NUMBER3/4 by sign. On a 64-bit build `ErtsDigit` is 8
/// bytes; the final digit hashes only 4 bytes when its high 32 bits are zero.
fn make_hash_bignum(h: &mut LegacyHasher, value: &num_bigint::BigInt) {
    let neg = value.is_negative();
    let magnitude = value.magnitude();
    let mut digits = magnitude.to_u64_digits(); // little-endian 64-bit limbs
    if digits.is_empty() {
        digits.push(0);
    }
    let last = digits.len() - 1;
    for (i, &d) in digits.iter().enumerate() {
        // Number of bytes to mix from this digit. Full 8 for all but the last;
        // the last digit drops to 4 when its high 32 bits are zero (OTP
        // `if (!(d >> 32)) k /= 2`).
        let nbytes = if i == last && (d >> 32) == 0 { 4 } else { 8 };
        let mut dd = d;
        for _ in 0..nbytes {
            h.hash = h
                .hash
                .wrapping_mul(FUNNY_NUMBER2)
                .wrapping_add((dd & 0xff) as u32);
            dd >>= 8;
        }
    }
    h.hash = h
        .hash
        .wrapping_mul(if neg { FUNNY_NUMBER4 } else { FUNNY_NUMBER3 });
}

/// OTP `make_hash` LIST_DEF arm with the string-byte optimisation.
///
/// While the head is a byte (`0..255`), each byte folds inline as
/// `hash = hash*FUNNY_NUMBER2 + byte`. A non-byte head recurses; the CDR is
/// pushed for the common loop. The proper/improper tail is then hashed, and a
/// trailing `MAKE_HASH_CDR_POST_OP` (`hash *= FUNNY_NUMBER8`) is folded after
/// EACH non-nil tail segment, matching OTP's `MAKE_HASH_CDR_PRE/POST` pairing.
fn make_hash_list(h: &mut LegacyHasher, stack: &mut Vec<LegacyWork>, list: Term) {
    // `list` is a cons cell on entry (callers guarantee it).
    let mut current = list;
    loop {
        let (head, tail) = match current.into_repr_owned() {
            ReprOwned::Cons(cell_h, cell_t) => (cell_h, cell_t),
            // Unreachable: only entered with a cons; the byte-loop and CdrPre
            // both re-check before recursing here.
            other => {
                stack.push(LegacyWork::ListPost);
                current = Term::from_repr_owned(other);
                // Hash the lone tail via the common loop (defensive).
                stack.push(LegacyWork::Term(current));
                return;
            }
        };

        if legacy_is_byte(&head) {
            let ReprView::Int(b) = head.view() else {
                unreachable!("legacy_is_byte guaranteed ReprView::Int(0..=255)")
            };
            // OTP string-byte optimisation: hash = hash*FUNNY_NUMBER2 + byte.
            h.hash = h.hash.wrapping_mul(FUNNY_NUMBER2).wrapping_add(b as u32);
            if matches!(tail.view(), ReprView::Cons(_, _)) {
                current = tail;
                continue;
            }
            // Tail is not a cons: this is the end of the chain. OTP pushes ONE
            // CDR_POST_OP then hashes the (nil/improper) tail.
            stack.push(LegacyWork::ListPost);
            stack.push(LegacyWork::Term(tail));
            return;
        }

        // Non-byte head: OTP pushes (CDR, CDR_PRE_OP) then hashes CAR. The
        // CDR_PRE_OP decides whether to continue the list or terminate with a
        // single CDR_POST_OP -- so the post-op fires exactly once for the whole
        // chain, never per segment.
        stack.push(LegacyWork::CdrPre(tail));
        stack.push(LegacyWork::Term(head));
        return;
    }
}

/// `erlang:phash/2` -- the LEGACY portable hash.
///
/// Returns a value in `1 .. Range` (1-based!). OTP source: `bif.c` `phash_2`:
///   - `Range` must be a positive integer in `1 .. 2^32` (the value `2^32` is
///     a documented special case meaning "no modulus").
///   - `final_hash = 1 + (make_hash(Term) % Range)` for an in-range `Range`.
///   - For the `2^32` special case, `final_hash = make_hash(Term) + 1` (which
///     may be `2^32`, a bignum, when the hash is `0xFFFFFFFF`).
///   - non-integer / out-of-range `Range` raises `badarg`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "phash", arity = 2, cost = 1)]
pub fn bif_phash_2(term: Term, range: Term) -> Result<Term, Exception> {
    // Decode Range: a positive integer in 1 ..= 2^32. The OTP check rejects
    // `u == 0` and `((u >> 16) >> 16) != 0` (i.e. >= 2^32), but accepts exactly
    // 2^32 via the `term_equals_2pow32` special case.
    let range_u: u64 = match range.view() {
        ReprView::Int(v) if v >= 1 => v as u64,
        ReprView::BigInt(b) => match u64::try_from(b) {
            Ok(u) if u >= 1 => u,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    if range_u > (1u64 << 32) {
        return Err(Exception::badarg_no_interner());
    }

    let hash = make_hash(&term) as u64;
    let final_hash: u64 = if range_u == (1u64 << 32) {
        // Special case: 1 + hash, no modulus. `hash + 1` can reach 2^32.
        hash + 1
    } else {
        1 + (hash % range_u)
    };
    Ok(Term::from(final_hash as i64))
}
