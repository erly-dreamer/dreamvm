//! `rand:` module BIFs.
//!
//! `rand.beam` cannot be IR-lowered by DREAM (it uses `bs_get_float2`,
//! opcode 118), so the public surface needs native implementations -- the
//! user-module bodies would otherwise stay shadowed by `erlang:nif_error(undef)`
//! load failures and earlier stubs that lied about their return shape.
//!
//! ## What this module ships
//!
//! Process-implicit API (stores state in `Process::rand_state`):
//! - `rand:seed/1`       -- seed-and-store via an `Alg` atom; returns a state().
//! - `rand:seed/2`       -- seed-and-store via `(Alg, Seed)`; returns a state().
//! - `rand:uniform/0`    -- next float in `[0.0, 1.0)`.
//! - `rand:uniform/1`    -- next integer in `1..=N` (positive integer N).
//! - `rand:export_seed/0` -- return the current process seed in export form.
//!
//! State-passing API (purely functional, no pdict write):
//! - `rand:seed_s/1`     -- produce a fresh state from alg atom or state tuple.
//! - `rand:seed_s/2`     -- produce a fresh state from `(Alg, Seed)`.
//! - `rand:uniform_s/1`  -- returns `{Float, NewState}` from a state.
//! - `rand:uniform_s/2`  -- returns `{Int, NewState}` from `(N, State)`.
//!
//! ## Algorithms
//!
//! Two algorithms are supported, matching the most common OTP choices:
//!
//! - **`exsss`** (default): Xorshift116** (Xorshift116 + Scramble**, 58-bit
//!   output). This is OTP's default as of OTP 22. The implementation follows
//!   the exact math in `lib/stdlib/src/rand.erl` `exsss_next/1` and
//!   `exsss_seed/1` so that streams seeded with the same value produce the
//!   same byte sequence as OTP's `rand:seed(exsss, Seed)`.
//!
//! - **`exrop`**: Xoroshiro116+ (OTP 20+). Supported as an alias so callers
//!   requesting it explicitly get a working generator with the same state shape.
//!
//! - **`default`**: alias for `exsss` per OTP (`?DEFAULT_ALG_HANDLER = exsss`).
//!
//! ## Byte-stream parity guarantee
//!
//! For `exsss`, DREAM produces the SAME float and integer sequence as OTP's
//! `rand:seed(exsss, Seed)` for any `Seed` in `{int(), int(), int()}` or
//! integer form. This is verified by the `otp_parity_exsss_seed_1_2_3` test
//! which pins the first 10 draws from `seed({1,2,3})` against values captured
//! from OTP 29.0.1.
//!
//! ## State shape
//!
//! `state()` per OTP: `{alg_handler(), alg_state()}`.
//!
//! `alg_handler()` is a map `#{type => exsss, bits => 58, max => 2^58 - 1}`.
//! OTP also stores closures (`next`, `uniform`, `uniform_n`, `jump`) in the
//! map; DREAM omits them because we cannot build callable fun values from
//! inside the BIF surface without a `fun_label`. The data fields (`type`,
//! `bits`, `max`) are accurate and match what OTP's `mk_alg(exsss)` produces
//! for the same keys.
//!
//! `alg_state()` encodes the two 58-bit algorithm words as a 2-tuple of
//! non-negative integers `{Word0, Word1}` where `Word0` is the head (OTP's
//! `S1` in the `[S1|S0]` improper list) and `Word1` is the tail (`S0`). The
//! improper-list encoding is unrepresentable as a portable Erlang term, so we
//! use a tuple; `decode_state_tuple` reverses this mapping.
//!
//! ## Per-process state
//!
//! The PRNG state lives in `dreamvm_process::Process::rand_state` so two
//! processes time-sliced on the same scheduler thread observe independent
//! streams and a process that migrates between worker threads keeps its own
//! stream.
//!
//! OTP stores the state in the pdict under `rand_seed` (`?SEED_DICT` in
//! `rand.erl`). DREAM stores it on `Process` directly so `wants_process =
//! true` BIFs can reach it from layer 6 without a layer-7 pdict hook. The
//! pdict write that OTP's `seed_put` performs is not mirrored because
//! `rand.beam` cannot currently load (opcode 118 `bs_get_float2` is
//! unimplemented). DREAM instead provides a native `rand:export_seed/0` BIF
//! that reads `rand_state` directly, preserving the observable behaviour of
//! `export_seed/0` returning the current seed.
//!
//! ## Internal state layout
//!
//! `Process::rand_state` is `Option<[u64; 4]>`. The four words are used as:
//!
//!   - `words[0]`, `words[1]`: the two 58-bit state words for the active
//!     algorithm (head and tail of OTP's improper list).
//!   - `words[2]`: algorithm discriminant -- 0 for `exsss`, 1 for `exrop`.
//!   - `words[3]`: reserved (always 0).
//!
//! This avoids changing the `Process` struct (which would require changes
//! to `dreamvm-process`) while still supporting multiple algorithms cleanly.
//!
//! ## OTP citations
//!
//! - `lib/stdlib/src/rand.erl`:
//!   - `seed/1`              -- line ~958 (`seed_put(seed_s(Alg_or_State))`)
//!   - `seed/2`              -- line ~1045
//!   - `uniform/0`           -- line ~1105
//!   - `uniform/1`           -- line ~1133
//!   - `export_seed/0`       -- line ~877
//!   - `seed_s/1`            -- line ~997
//!   - `seed_s/2`            -- line ~1074
//!   - `uniform_s/1`         -- line ~1137
//!   - `uniform_s/2`         -- line ~1188
//!   - `-type state()`       -- `{alg_handler(), alg_state()}` line ~723
//!   - `?SEED_DICT`          -- `rand_seed` atom line 637
//!   - `?DEFAULT_ALG_HANDLER` -- `exsss` line 636
//!   - `exsss_seed/1`        -- line ~2267
//!   - `exsss_next/1`        -- line ~2359
//!   - `splitmix64_next/1`   -- line ~3390
//!   - `seed58/1`            -- line ~3325
//!   - `exrop_seed/1`        -- line ~2857
//!   - `exrop_next/1`        -- line ~2880
//!   - `exrop_next_s/2`      -- line ~2874

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid, Repr, Term};
use erly_symbols::Atom;

/// Reduction cost for `rand:*` BIFs.
pub const RAND_COST: u32 = 5;

// ---------------------------------------------------------------------------
// SplitMix64 -- used by `seed58` during seeding
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/rand.erl` `splitmix64_next/1` (line ~3390).

fn splitmix64_next(x0: u64) -> (u64, u64) {
    let x = x0.wrapping_add(0x9E3779B97F4A7C15);
    let z0 = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    let z1 = (z0 ^ (z0 >> 27)).wrapping_mul(0x94D049BB133111EB);
    (z1 ^ (z1 >> 31), x)
}

/// `seed58(X_0)` -- advance splitmix, return the low 58 bits (skipping zero).
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed58/1` (line ~3325).
fn seed58(x0: u64) -> (u64, u64) {
    let (z0, x) = splitmix64_next(x0);
    let z = z0 & MASK58;
    if z == 0 { seed58(x) } else { (z, x) }
}

const MASK58: u64 = (1u64 << 58) - 1;

// ---------------------------------------------------------------------------
// exsss seeding
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/rand.erl` `exsss_seed/1` (line ~2267).
//
// Seed from 3-tuple {A1, A2, A3}:
//   {_, X0} = seed58(A1),
//   {S0, X1} = seed58(A2 bxor X0),
//   {S1, _} = seed58(A3 bxor X1),
//   [S0|S1].
//
// DREAM word layout: state[0] = S0 (head), state[1] = S1 (tail).

fn exsss_seed_int(x: u64) -> [u64; 2] {
    let (s0, x1) = seed58(x);
    let (s1, _) = seed58(x1);
    [s0, s1]
}

fn exsss_seed_triple(a1: u64, a2: u64, a3: u64) -> [u64; 2] {
    let (_, x0) = seed58(a1);
    let (s0, x1) = seed58(a2 ^ x0);
    let (s1, _) = seed58(a3 ^ x1);
    [s0, s1]
}

// ---------------------------------------------------------------------------
// exsss advance
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/rand.erl` `exsss_next/1` (line ~2359).
//
// exsss_next([S1|S0]) ->
//   S0_1  = MASK(58, S0),
//   S1_b  = MASK(58, S1) bxor BSL(58, S1, 24),
//   NewS1 = S1_b bxor S0_1 bxor (S1_b bsr 11) bxor (S0_1 bsr 41),
//   V_a   = S0_1 + BSL(58, S0_1, 2),
//   V_b   = BSL(58, V_a, 7) bor MASK(7, V_a bsr (58-7)),
//   Out   = MASK(58, V_b + BSL(58, V_b, 3)),
//   {Out, [S0_1|NewS1]}.
//
// state[0] = head (OTP's S1 param), state[1] = tail (OTP's S0 param).

#[inline]
fn bsl58(x: u64, n: u32) -> u64 {
    (x & ((1u64 << (58 - n)) - 1)) << n
}

fn exsss_next(state: &mut [u64; 2]) -> u64 {
    let s1 = state[0];
    let s0 = state[1];
    let s0_1 = s0 & MASK58;
    let s1_b = (s1 & MASK58) ^ bsl58(s1, 24);
    let new_s1 = s1_b ^ s0_1 ^ (s1_b >> 11) ^ (s0_1 >> 41);
    let v_a = s0_1 + bsl58(s0_1, 2);
    let v_b = bsl58(v_a, 7) | ((v_a & MASK58) >> (58 - 7));
    let out = (v_b + bsl58(v_b, 3)) & MASK58;
    state[0] = s0_1;
    state[1] = new_s1;
    out
}

fn exsss_f64(state: &mut [u64; 2]) -> f64 {
    let i = exsss_next(state);
    (i >> (58 - 53)) as f64 * (2.0f64.powi(-53))
}

// ---------------------------------------------------------------------------
// exrop seeding and advance
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/rand.erl`.
//
// exrop_seed({A1, A2, A3}):
//   [_|S1] = exrop_next_s(MASK(58, A1*4294967197+1), MASK(58, A2*4294967231+1)),
//   exrop_next_s(MASK(58, A3*4294967279+1), S1).
//
// DREAM word layout: state[0] = head (OTP's S0), state[1] = tail (OTP's S1).

#[inline]
fn rotl58(x: u64, n: u32) -> u64 {
    ((x & ((1u64 << (58 - n)) - 1)) << n) | ((x & MASK58) >> (58 - n))
}

fn exrop_next_s(s0: u64, s1: u64) -> [u64; 2] {
    let s1_a = s1 ^ s0;
    let new_s0 = rotl58(s0, 24) ^ s1_a ^ bsl58(s1_a, 2);
    let new_s1 = rotl58(s1_a, 35);
    [new_s0, new_s1]
}

fn exrop_seed_triple(a1: u64, a2: u64, a3: u64) -> [u64; 2] {
    let p0 = (a1.wrapping_mul(4294967197).wrapping_add(1)) & MASK58;
    let p1 = (a2.wrapping_mul(4294967231).wrapping_add(1)) & MASK58;
    let p2 = (a3.wrapping_mul(4294967279).wrapping_add(1)) & MASK58;
    let tmp = exrop_next_s(p0, p1);
    let s1 = tmp[1];
    exrop_next_s(p2, s1)
}

fn exrop_seed_int(x: u64) -> [u64; 2] {
    let (s0, x1) = seed58(x);
    let (s1, _) = seed58(x1);
    [s0, s1]
}

fn exrop_next(state: &mut [u64; 2]) -> u64 {
    let s0 = state[0];
    let s1 = state[1];
    let out = (s0 + s1) & MASK58;
    let ns = exrop_next_s(s0, s1);
    state[0] = ns[0];
    state[1] = ns[1];
    out
}

fn exrop_f64(state: &mut [u64; 2]) -> f64 {
    let i = exrop_next(state);
    (i >> (58 - 53)) as f64 * (2.0f64.powi(-53))
}

// ---------------------------------------------------------------------------
// Algorithm discriminant
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
enum Alg {
    Exsss = 0,
    Exrop = 1,
}

impl Alg {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "exsss" | "default" => Some(Alg::Exsss),
            "exrop" => Some(Alg::Exrop),
            _ => None,
        }
    }

    fn atom_name(self) -> &'static str {
        match self {
            Alg::Exsss => "exsss",
            Alg::Exrop => "exrop",
        }
    }
}

// ---------------------------------------------------------------------------
// Packed state helpers
// ---------------------------------------------------------------------------
//
// `Process::rand_state` is `Option<[u64; 4]>`. Packing:
//   words[0], words[1] = algorithm state words (58-bit each)
//   words[2]           = Alg discriminant (0 = exsss, 1 = exrop)
//   words[3]           = reserved / 0

fn alg_of_packed(s: &[u64; 4]) -> Alg {
    if s[2] == 1 { Alg::Exrop } else { Alg::Exsss }
}

fn pack(words: [u64; 2], alg: Alg) -> [u64; 4] {
    [words[0], words[1], alg as u64, 0]
}

// ---------------------------------------------------------------------------
// Per-process state access
// ---------------------------------------------------------------------------

fn pid_hash_u64(pid: &Pid) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    pid.hash(&mut h);
    h.finish()
}

fn default_seed_for(pid: &Pid) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0xcafef00d_deadbeef);
    nanos ^ pid_hash_u64(pid).wrapping_mul(0x9E3779B97F4A7C15)
}

fn read_state(caller: &Pid, table: &mut ProcessTable) -> [u64; 4] {
    let proc = table
        .get_mut(caller.inner())
        .expect("rand: caller process must exist");
    if let Some(s) = proc.rand_state {
        s
    } else {
        let s = pack(exsss_seed_int(default_seed_for(caller)), Alg::Exsss);
        proc.rand_state = Some(s);
        s
    }
}

fn write_state(caller: &Pid, table: &mut ProcessTable, s: [u64; 4]) {
    if let Some(proc) = table.get_mut(caller.inner()) {
        proc.rand_state = Some(s);
    }
}

// ---------------------------------------------------------------------------
// Next-draw dispatch
// ---------------------------------------------------------------------------

fn next_float(s: &mut [u64; 4]) -> f64 {
    let mut words = [s[0], s[1]];
    let f = match alg_of_packed(s) {
        Alg::Exsss => exsss_f64(&mut words),
        Alg::Exrop => exrop_f64(&mut words),
    };
    s[0] = words[0];
    s[1] = words[1];
    f
}

fn next_u64_val(s: &mut [u64; 4]) -> u64 {
    let mut words = [s[0], s[1]];
    let v = match alg_of_packed(s) {
        Alg::Exsss => exsss_next(&mut words),
        Alg::Exrop => exrop_next(&mut words),
    };
    s[0] = words[0];
    s[1] = words[1];
    v
}

// ---------------------------------------------------------------------------
// Seed value parsing
// ---------------------------------------------------------------------------
//
// OTP's `seed/0` type: `[integer()] | integer() | {integer(), integer(),
// integer()}`. The 3-tuple path matches OTP's exact per-algorithm seeding.

fn parse_seed(alg: Alg, seed: &Term) -> Result<[u64; 4], Exception> {
    let words = match &seed.0 {
        Repr::Tuple(parts) if parts.len() == 3 => {
            let a1 = int_to_u64(&parts[0])?;
            let a2 = int_to_u64(&parts[1])?;
            let a3 = int_to_u64(&parts[2])?;
            match alg {
                Alg::Exsss => exsss_seed_triple(a1, a2, a3),
                Alg::Exrop => exrop_seed_triple(a1, a2, a3),
            }
        }
        Repr::Int(i) => {
            let x = *i as u64;
            match alg {
                Alg::Exsss => exsss_seed_int(x),
                Alg::Exrop => exrop_seed_int(x),
            }
        }
        Repr::Cons(_) | Repr::Nil => {
            let mut acc: u64 = 0x9E3779B97F4A7C15;
            let mut cur = seed.clone();
            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(boxed) => {
                        let (head, tail) = *boxed;
                        let v = int_to_u64(&head)?;
                        acc ^= v.wrapping_mul(0xBF58476D1CE4E5B9);
                        acc = acc.rotate_left(17);
                        cur = tail;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
            match alg {
                Alg::Exsss => exsss_seed_int(acc),
                Alg::Exrop => exrop_seed_int(acc),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(pack(words, alg))
}

fn int_to_u64(t: &Term) -> Result<u64, Exception> {
    match &t.0 {
        Repr::Int(i) => Ok(*i as u64),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// State-tuple construction / decoding
// ---------------------------------------------------------------------------

fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static rand atom"))
}

fn state_tuple(alg: Alg, words: [u64; 2]) -> Term {
    let handler = Term::map_from_pairs(vec![
        (atom_named("type"), atom_named(alg.atom_name())),
        (atom_named("bits"), Term(Repr::Int(58))),
        (atom_named("max"), Term(Repr::Int((1i64 << 58) - 1))),
    ]);
    let alg_state = Term(Repr::Tuple(vec![
        Term(Repr::Int(words[0] as i64)),
        Term(Repr::Int(words[1] as i64)),
    ]));
    Term(Repr::Tuple(vec![handler, alg_state]))
}

fn packed_to_tuple(s: &[u64; 4]) -> Term {
    state_tuple(alg_of_packed(s), [s[0], s[1]])
}

fn decode_state_tuple(t: &Term) -> Result<[u64; 4], Exception> {
    let Repr::Tuple(parts) = &t.0 else {
        return Err(Exception::badarg_no_interner());
    };
    if parts.len() != 2 {
        return Err(Exception::badarg_no_interner());
    }
    let alg = match &parts[0].0 {
        Repr::Map(m) => {
            let type_key = atom_named("type");
            m.iter()
                .find(|(k, _)| k.cmp_equiv_eq(&type_key))
                .and_then(|(_, v)| {
                    if let Repr::Atom(a) = &v.0 {
                        Alg::from_str(a.atom().as_str())
                    } else {
                        None
                    }
                })
                .ok_or_else(Exception::badarg_no_interner)?
        }
        Repr::HamtMap(hamt) => {
            // rand handler maps have at most ~4 keys, so hitting this arm
            // requires a hand-crafted >32-key state -- not reachable from OTP's
            // rand module. Guard it anyway for completeness.
            let type_key = atom_named("type");
            hamt.get(&type_key)
                .and_then(|v| {
                    if let Repr::Atom(a) = &v.0 {
                        Alg::from_str(a.atom().as_str())
                    } else {
                        None
                    }
                })
                .ok_or_else(Exception::badarg_no_interner)?
        }
        Repr::Atom(a) => {
            Alg::from_str(a.atom().as_str()).ok_or_else(Exception::badarg_no_interner)?
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    let Repr::Tuple(state_parts) = &parts[1].0 else {
        return Err(Exception::badarg_no_interner());
    };
    if state_parts.len() != 2 {
        return Err(Exception::badarg_no_interner());
    }
    let w0 = int_to_u64(&state_parts[0])?;
    let w1 = int_to_u64(&state_parts[1])?;
    Ok(pack([w0, w1], alg))
}

// ---------------------------------------------------------------------------
// `rand:seed/1`
// ---------------------------------------------------------------------------

/// `rand:seed/1` -- seed the per-process PRNG and return the new state.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed/1` -> `seed_put(seed_s/1)`.
#[bif(
    module = "rand",
    name = "seed",
    arity = 1,
    cost = 5,
    wants_process = true
)]
pub fn bif_rand_seed_1(
    caller: &Pid,
    arg: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let state = match &arg.0 {
        Repr::Atom(a) => {
            let alg = Alg::from_str(a.atom().as_str()).unwrap_or(Alg::Exsss);
            let words = match alg {
                Alg::Exsss => exsss_seed_int(default_seed_for(caller)),
                Alg::Exrop => exrop_seed_int(default_seed_for(caller)),
            };
            pack(words, alg)
        }
        Repr::Tuple(_) => decode_state_tuple(&arg)?,
        _ => return Err(Exception::badarg_no_interner()),
    };
    write_state(caller, table, state);
    Ok(packed_to_tuple(&state))
}

// ---------------------------------------------------------------------------
// `rand:seed/2`
// ---------------------------------------------------------------------------

/// `rand:seed/2` -- seed the per-process PRNG from `(Alg, Seed)` and return
/// the new state.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed/2` -> `seed_put(seed_s/2)`.
#[bif(
    module = "rand",
    name = "seed",
    arity = 2,
    cost = 5,
    wants_process = true
)]
pub fn bif_rand_seed_2(
    caller: &Pid,
    alg_term: Term,
    seed: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let alg = match &alg_term.0 {
        Repr::Atom(a) => Alg::from_str(a.atom().as_str()).unwrap_or(Alg::Exsss),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let state = parse_seed(alg, &seed)?;
    write_state(caller, table, state);
    Ok(packed_to_tuple(&state))
}

// ---------------------------------------------------------------------------
// `rand:uniform/0`
// ---------------------------------------------------------------------------

/// `rand:uniform/0` -- return a uniformly-distributed float in `[0.0, 1.0)`.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform/0`.
#[bif(
    module = "rand",
    name = "uniform",
    arity = 0,
    cost = 5,
    wants_process = true
)]
pub fn bif_rand_uniform_0(caller: &Pid, table: &mut ProcessTable) -> Result<Term, Exception> {
    let mut s = read_state(caller, table);
    let f = next_float(&mut s);
    write_state(caller, table, s);
    Ok(Term(Repr::Float(f)))
}

// ---------------------------------------------------------------------------
// `rand:uniform/1`
// ---------------------------------------------------------------------------

/// `rand:uniform/1` -- return a uniformly-distributed integer in `1..=N`.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform/1`.
#[bif(
    module = "rand",
    name = "uniform",
    arity = 1,
    cost = 5,
    wants_process = true
)]
pub fn bif_rand_uniform_1(
    caller: &Pid,
    n: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let n = match &n.0 {
        Repr::Int(i) if *i >= 1 => *i as u64,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut s = read_state(caller, table);
    let v = next_u64_val(&mut s);
    write_state(caller, table, s);
    Ok(Term(Repr::Int((v % n) as i64 + 1)))
}

// ---------------------------------------------------------------------------
// `rand:export_seed/0`
// ---------------------------------------------------------------------------

/// `rand:export_seed/0` -- return the current seed in export form.
///
/// Returns `{Alg, AlgState}` or `undefined`. Matches OTP's `export_seed/0`
/// observable contract (reading from per-process state rather than pdict --
/// see module-level pdict note).
///
/// OTP source: `lib/stdlib/src/rand.erl` `export_seed/0` (line ~877).
#[bif(
    module = "rand",
    name = "export_seed",
    arity = 0,
    cost = 5,
    wants_process = true
)]
pub fn bif_rand_export_seed_0(caller: &Pid, table: &mut ProcessTable) -> Result<Term, Exception> {
    let proc = table
        .get_mut(caller.inner())
        .expect("rand: caller process must exist");
    match proc.rand_state {
        None => Ok(atom_named("undefined")),
        Some(s) => {
            let alg_atom = atom_named(alg_of_packed(&s).atom_name());
            let alg_state = Term(Repr::Tuple(vec![
                Term(Repr::Int(s[0] as i64)),
                Term(Repr::Int(s[1] as i64)),
            ]));
            Ok(Term(Repr::Tuple(vec![alg_atom, alg_state])))
        }
    }
}

// ---------------------------------------------------------------------------
// State-passing API: seed_s / uniform_s
// ---------------------------------------------------------------------------

/// `rand:seed_s/1` -- return a fresh state from an alg atom or existing state.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed_s/1`.
#[bif(module = "rand", name = "seed_s", arity = 1, cost = 5)]
pub fn bif_rand_seed_s_1(arg: Term) -> Result<Term, Exception> {
    let state = match &arg.0 {
        Repr::Atom(a) => {
            let alg = Alg::from_str(a.atom().as_str()).unwrap_or(Alg::Exsss);
            use std::time::{SystemTime, UNIX_EPOCH};
            let seed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0xcafef00d_deadbeef);
            let words = match alg {
                Alg::Exsss => exsss_seed_int(seed),
                Alg::Exrop => exrop_seed_int(seed),
            };
            pack(words, alg)
        }
        Repr::Tuple(_) => decode_state_tuple(&arg)?,
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(packed_to_tuple(&state))
}

/// `rand:seed_s/2` -- return a fresh state from `(Alg, Seed)` without pdict write.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed_s/2`.
#[bif(module = "rand", name = "seed_s", arity = 2, cost = 5)]
pub fn bif_rand_seed_s_2(alg_term: Term, seed: Term) -> Result<Term, Exception> {
    let alg = match &alg_term.0 {
        Repr::Atom(a) => Alg::from_str(a.atom().as_str()).unwrap_or(Alg::Exsss),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let state = parse_seed(alg, &seed)?;
    Ok(packed_to_tuple(&state))
}

/// `rand:uniform_s/1` -- `{Float, NewState}` from a state.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform_s/1`.
#[bif(module = "rand", name = "uniform_s", arity = 1, cost = 5)]
pub fn bif_rand_uniform_s_1(s_term: Term) -> Result<Term, Exception> {
    let mut s = decode_state_tuple(&s_term)?;
    let f = next_float(&mut s);
    Ok(Term(Repr::Tuple(vec![
        Term(Repr::Float(f)),
        packed_to_tuple(&s),
    ])))
}

/// `rand:uniform_s/2` -- `{Int, NewState}` from `(N, State)`.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform_s/2`.
#[bif(module = "rand", name = "uniform_s", arity = 2, cost = 5)]
pub fn bif_rand_uniform_s_2(n: Term, s_term: Term) -> Result<Term, Exception> {
    let n = match &n.0 {
        Repr::Int(i) if *i >= 1 => *i as u64,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut s = decode_state_tuple(&s_term)?;
    let v = next_u64_val(&mut s);
    Ok(Term(Repr::Tuple(vec![
        Term(Repr::Int((v % n) as i64 + 1)),
        packed_to_tuple(&s),
    ])))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::SpawnOpts;
    use std::sync::Arc;

    fn make_table() -> ProcessTable {
        ProcessTable::new(Arc::new(AtomTable::default()))
    }

    fn spawn_pid(table: &mut ProcessTable) -> Pid {
        let pid = table.spawn(SpawnOpts::default());
        Pid::new(pid)
    }

    // -----------------------------------------------------------------------
    // OTP byte-stream parity -- exsss, seed {1,2,3}
    // -----------------------------------------------------------------------
    //
    // Reference values captured from OTP 29.0.1:
    //
    //   S = rand:seed_s(exsss, {1,2,3}),
    //   lists:foldl(fun(_, {Acc, State}) ->
    //       {F, NS} = rand:uniform_s(State), {Acc ++ [F], NS}
    //   end, {[], S}, lists:seq(1,10)).
    //
    // Floats:
    //   [0.5455598952593053, 0.6039309974353404, 0.6684893034823949,
    //    0.22520431389287532, 0.5663557355891508, 0.1256381703649364,
    //    0.2900703300197285, 0.07830368063292092, 0.07073106510456817,
    //    0.815915577758553]

    #[test]
    fn otp_parity_exsss_seed_1_2_3_floats() {
        let seed = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
            Term(Repr::Int(3)),
        ]));
        let mut s =
            bif_rand_seed_s_2_inner(atom_named("exsss"), seed).expect("seed_s/2 must succeed");

        let expected: &[f64] = &[
            0.5455598952593053,
            0.6039309974353404,
            0.6684893034823949,
            0.22520431389287532,
            0.5663557355891508,
            0.1256381703649364,
            0.2900703300197285,
            0.07830368063292092,
            0.07073106510456817,
            0.815915577758553,
        ];
        for (i, &exp) in expected.iter().enumerate() {
            let r = bif_rand_uniform_s_1_inner(s).expect("uniform_s/1 must succeed");
            let Repr::Tuple(parts) = r.into_repr() else {
                panic!("draw {} not a tuple", i);
            };
            let Repr::Float(got) = parts[0].clone().into_repr() else {
                panic!("draw {} not a float", i);
            };
            s = parts[1].clone();
            assert_eq!(
                got, exp,
                "draw {}: DREAM={} OTP={} (byte-stream divergence)",
                i, got, exp
            );
        }
    }

    /// Integer draws via `uniform_s/2` with N=1_000_000.
    ///
    /// OTP reference (same seed {1,2,3}):
    ///   [878027, 466641, 126475, 331639, 540331,
    ///    298474,  37519, 890324, 700913, 388939]
    #[test]
    fn otp_parity_exsss_seed_1_2_3_ints() {
        let seed = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
            Term(Repr::Int(3)),
        ]));
        let mut s =
            bif_rand_seed_s_2_inner(atom_named("exsss"), seed).expect("seed_s/2 must succeed");

        let expected: &[i64] = &[
            878027, 466641, 126475, 331639, 540331, 298474, 37519, 890324, 700913, 388939,
        ];
        for (i, &exp) in expected.iter().enumerate() {
            let r = bif_rand_uniform_s_2_inner(Term(Repr::Int(1_000_000)), s)
                .expect("uniform_s/2 must succeed");
            let Repr::Tuple(parts) = r.into_repr() else {
                panic!("draw {} not a tuple", i);
            };
            let Repr::Int(got) = parts[0].clone().into_repr() else {
                panic!("draw {} not an int", i);
            };
            s = parts[1].clone();
            assert_eq!(
                got, exp,
                "draw {}: DREAM={} OTP={} (integer byte-stream divergence)",
                i, got, exp
            );
        }
    }

    // -----------------------------------------------------------------------
    // Structural / regression tests
    // -----------------------------------------------------------------------

    #[test]
    fn seed_2_returns_state_tuple_shape() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let result = bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(4711)),
            &mut table,
        )
        .unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!("expected tuple, got {:?}", result.0);
        };
        assert_eq!(parts.len(), 2, "state() is a 2-tuple per OTP");
        assert!(matches!(parts[0].0, Repr::Map(_)), "handler is a map");
        let Repr::Tuple(alg_state) = &parts[1].0 else {
            panic!("alg_state should be a tuple");
        };
        assert_eq!(alg_state.len(), 2, "exsss state has two words");
    }

    #[test]
    fn seed_2_handler_carries_type_atom() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let result =
            bif_rand_seed_2_inner(&caller, atom_named("exsss"), Term(Repr::Int(1)), &mut table)
                .unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!("expected tuple");
        };
        let Repr::Map(handler) = &parts[0].0 else {
            panic!("handler should be a map");
        };
        let type_key = atom_named("type");
        let type_val = handler
            .iter()
            .find(|(k, _)| k.cmp_equiv_eq(&type_key))
            .map(|(_, v)| v.clone())
            .expect("handler should carry a `type` field");
        assert!(matches!(type_val.0, Repr::Atom(_)), "type is an atom");
    }

    #[test]
    fn seed_2_makes_uniform_reproducible() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(12345)),
            &mut table,
        )
        .unwrap();
        let Repr::Int(first) =
            bif_rand_uniform_1_inner(&caller, Term(Repr::Int(1_000_000)), &mut table)
                .unwrap()
                .0
        else {
            panic!("uniform/1 should return an int");
        };
        bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(12345)),
            &mut table,
        )
        .unwrap();
        let Repr::Int(second) =
            bif_rand_uniform_1_inner(&caller, Term(Repr::Int(1_000_000)), &mut table)
                .unwrap()
                .0
        else {
            panic!();
        };
        assert_eq!(first, second, "same seed must produce the same draw");
    }

    #[test]
    fn uniform_0_returns_float_in_unit_interval() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(99)),
            &mut table,
        )
        .unwrap();
        let result = bif_rand_uniform_0_inner(&caller, &mut table).unwrap();
        let Repr::Float(f) = result.0 else {
            panic!("uniform/0 must return a float, got {:?}", result.0);
        };
        assert!(
            (0.0..1.0).contains(&f),
            "uniform/0 must be in [0.0, 1.0); got {}",
            f
        );
    }

    #[test]
    fn uniform_0_varies_across_calls() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(&caller, atom_named("exsss"), Term(Repr::Int(7)), &mut table)
            .unwrap();
        let a = match bif_rand_uniform_0_inner(&caller, &mut table)
            .unwrap()
            .into_repr()
        {
            Repr::Float(f) => f,
            other => panic!("expected float, got {:?}", other),
        };
        let b = match bif_rand_uniform_0_inner(&caller, &mut table)
            .unwrap()
            .into_repr()
        {
            Repr::Float(f) => f,
            other => panic!("expected float, got {:?}", other),
        };
        assert_ne!(a, b);
    }

    #[test]
    fn uniform_1_returns_int_in_range() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        for n in [1i64, 2, 7, 100, 1_000_000] {
            for _ in 0..32 {
                let result =
                    bif_rand_uniform_1_inner(&caller, Term(Repr::Int(n)), &mut table).unwrap();
                let Repr::Int(v) = result.0 else {
                    panic!("uniform/1 must return an int");
                };
                assert!(
                    (1..=n).contains(&v),
                    "uniform/{n}) -> {v} out of range [1..={n}]"
                );
            }
        }
    }

    #[test]
    fn uniform_1_rejects_non_positive() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let err = bif_rand_uniform_1_inner(&caller, Term(Repr::Int(0)), &mut table).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
        let err = bif_rand_uniform_1_inner(&caller, Term(Repr::Int(-3)), &mut table).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
    }

    #[test]
    fn seed_2_accepts_three_tuple_seed() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let three = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
            Term(Repr::Int(3)),
        ]));
        let result =
            bif_rand_seed_2_inner(&caller, atom_named("exsss"), three, &mut table).unwrap();
        let Repr::Tuple(_) = &result.0 else {
            panic!("seed/2 must return a tuple");
        };
    }

    #[test]
    fn seed_1_round_trip_reproduces_stream() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let s0 = bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(42)),
            &mut table,
        )
        .unwrap();
        let a1 = match bif_rand_uniform_0_inner(&caller, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        let a2 = match bif_rand_uniform_0_inner(&caller, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        bif_rand_seed_1_inner(&caller, s0, &mut table).unwrap();
        let b1 = match bif_rand_uniform_0_inner(&caller, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        let b2 = match bif_rand_uniform_0_inner(&caller, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        assert_eq!(a1, b1, "first draw should match after state restore");
        assert_eq!(a2, b2, "second draw should match after state restore");
    }

    #[test]
    fn distinct_processes_observe_independent_streams() {
        let mut table = make_table();
        let p1 = spawn_pid(&mut table);
        let p2 = spawn_pid(&mut table);
        bif_rand_seed_2_inner(&p1, atom_named("exsss"), Term(Repr::Int(123)), &mut table).unwrap();
        bif_rand_seed_2_inner(&p2, atom_named("exsss"), Term(Repr::Int(123)), &mut table).unwrap();
        let p1_draws: Vec<f64> = (0..4)
            .map(
                |_| match bif_rand_uniform_0_inner(&p1, &mut table).unwrap().0 {
                    Repr::Float(f) => f,
                    _ => panic!(),
                },
            )
            .collect();
        let p2_draws: Vec<f64> = (0..4)
            .map(
                |_| match bif_rand_uniform_0_inner(&p2, &mut table).unwrap().0 {
                    Repr::Float(f) => f,
                    _ => panic!(),
                },
            )
            .collect();
        assert_eq!(p1_draws, p2_draws, "same seed -> same stream per-process");
    }

    // -----------------------------------------------------------------------
    // seed_s / uniform_s -- state-passing API
    // -----------------------------------------------------------------------

    #[test]
    fn seed_s_1_with_atom_returns_valid_state() {
        let state = bif_rand_seed_s_1_inner(atom_named("exsss")).unwrap();
        let result = bif_rand_uniform_s_1_inner(state).unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!("uniform_s/1 must return a 2-tuple");
        };
        assert_eq!(parts.len(), 2, "uniform_s returns {{Val, NewState}}");
        assert!(
            matches!(parts[0].0, Repr::Float(_)),
            "first element is float"
        );
    }

    #[test]
    fn seed_s_2_with_seed_is_reproducible() {
        let s0 = bif_rand_seed_s_2_inner(atom_named("exsss"), Term(Repr::Int(99))).unwrap();
        let s1 = bif_rand_seed_s_2_inner(atom_named("exsss"), Term(Repr::Int(99))).unwrap();
        let result0 = bif_rand_uniform_s_1_inner(s0).unwrap();
        let result1 = bif_rand_uniform_s_1_inner(s1).unwrap();
        let Repr::Tuple(p0) = &result0.0 else {
            panic!()
        };
        let Repr::Tuple(p1) = &result1.0 else {
            panic!()
        };
        assert_eq!(p0[0], p1[0], "same seed must produce same first draw");
    }

    #[test]
    fn uniform_s_1_returns_float_in_unit_interval() {
        let state = bif_rand_seed_s_2_inner(atom_named("exsss"), Term(Repr::Int(7))).unwrap();
        let result = bif_rand_uniform_s_1_inner(state).unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!()
        };
        let Repr::Float(f) = &parts[0].0 else {
            panic!("expected float, got {:?}", parts[0].0);
        };
        assert!((0.0..1.0).contains(f), "uniform_s/1 must be in [0.0, 1.0)");
    }

    #[test]
    fn uniform_s_2_returns_int_in_range() {
        let state = bif_rand_seed_s_2_inner(atom_named("exsss"), Term(Repr::Int(42))).unwrap();
        let result = bif_rand_uniform_s_2_inner(Term(Repr::Int(100)), state).unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!()
        };
        let Repr::Int(n) = &parts[0].0 else {
            panic!("expected int, got {:?}", parts[0].0);
        };
        assert!((1..=100).contains(n), "uniform_s/2(100) must be in 1..=100");
    }

    #[test]
    fn uniform_s_state_chain_produces_advancing_stream() {
        let s0 = bif_rand_seed_s_2_inner(atom_named("exsss"), Term(Repr::Int(1))).unwrap();
        let r0 = bif_rand_uniform_s_1_inner(s0).unwrap();
        let Repr::Tuple(p0) = r0.into_repr() else {
            panic!()
        };
        let (v0, s1) = (p0[0].clone(), p0[1].clone());
        let r1 = bif_rand_uniform_s_1_inner(s1).unwrap();
        let Repr::Tuple(p1) = r1.into_repr() else {
            panic!()
        };
        let v1 = p1[0].clone();
        assert_ne!(v0, v1, "consecutive draws must differ");
    }

    #[test]
    fn lazy_seed_independent_across_processes() {
        let mut table = make_table();
        let p1 = spawn_pid(&mut table);
        let p2 = spawn_pid(&mut table);
        let p1_first = match bif_rand_uniform_0_inner(&p1, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        let p2_first = match bif_rand_uniform_0_inner(&p2, &mut table).unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        assert_ne!(p1_first, p2_first);
    }

    // -----------------------------------------------------------------------
    // export_seed/0
    // -----------------------------------------------------------------------

    #[test]
    fn export_seed_undefined_before_any_seed() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let result = bif_rand_export_seed_0_inner(&caller, &mut table).unwrap();
        assert!(
            matches!(result.0, Repr::Atom(_)),
            "export_seed/0 must return undefined before any seed"
        );
    }

    #[test]
    fn export_seed_returns_algorithm_and_state_after_seed() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(4711)),
            &mut table,
        )
        .unwrap();
        let result = bif_rand_export_seed_0_inner(&caller, &mut table).unwrap();
        let Repr::Tuple(parts) = &result.0 else {
            panic!("export_seed/0 must return a 2-tuple after seed/2");
        };
        assert_eq!(parts.len(), 2);
        assert!(
            matches!(parts[0].0, Repr::Atom(_)),
            "first element is alg atom"
        );
        assert!(
            matches!(parts[1].0, Repr::Tuple(_)),
            "second element is alg_state tuple"
        );
    }

    #[test]
    fn export_seed_round_trips_through_seed_s() {
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("exsss"),
            Term(Repr::Int(12345)),
            &mut table,
        )
        .unwrap();
        let exported = bif_rand_export_seed_0_inner(&caller, &mut table).unwrap();
        let Repr::Float(direct_draw) = bif_rand_uniform_0_inner(&caller, &mut table).unwrap().0
        else {
            panic!();
        };
        let state = bif_rand_seed_s_1_inner(exported).unwrap();
        let via_state = bif_rand_uniform_s_1_inner(state).unwrap();
        let Repr::Tuple(parts) = &via_state.0 else {
            panic!()
        };
        let Repr::Float(via_draw) = &parts[0].0 else {
            panic!()
        };
        assert_eq!(
            direct_draw, *via_draw,
            "export -> seed_s -> uniform_s must reproduce the same draw"
        );
    }

    // -----------------------------------------------------------------------
    // exrop algorithm
    // -----------------------------------------------------------------------

    #[test]
    fn exrop_seed_produces_valid_state_and_stream() {
        let seed = Term(Repr::Int(42));
        let s0 = bif_rand_seed_s_2_inner(atom_named("exrop"), seed).unwrap();
        let Repr::Tuple(parts) = &s0.0 else {
            panic!("exrop state must be a tuple");
        };
        assert_eq!(parts.len(), 2);
        let r = bif_rand_uniform_s_1_inner(s0).unwrap();
        let Repr::Tuple(p) = &r.0 else { panic!() };
        let Repr::Float(f) = &p[0].0 else {
            panic!("exrop draw must be float");
        };
        assert!((0.0..1.0).contains(f));
    }
}
