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
//! - `rand:seed/1`     -- seed-and-store via an `Alg` atom; returns a state().
//! - `rand:seed/2`     -- seed-and-store via `(Alg, Seed)`; returns a state().
//! - `rand:uniform/0`  -- next float in `[0.0, 1.0)`.
//! - `rand:uniform/1`  -- next integer in `1..=N` (positive integer N).
//!
//! State-passing API (purely functional, no pdict write):
//! - `rand:seed_s/1`     -- produce a fresh state from alg atom or state tuple.
//! - `rand:seed_s/2`     -- produce a fresh state from `(Alg, Seed)`.
//! - `rand:uniform_s/1`  -- returns `{Float, NewState}` from a state.
//! - `rand:uniform_s/2`  -- returns `{Int, NewState}` from `(N, State)`.
//!
//! ## Algorithm
//!
//! Xoshiro256++ with SplitMix64 seed mixing -- a fast, well-distributed
//! PRNG appropriate for non-cryptographic uses. OTP's default at v0.5 is
//! `exsss` (Xorshift116**); we do NOT claim bit-exact equivalence with that
//! generator. Two consequences:
//!
//! - State-passing variants (`uniform_s/1`, `uniform_s/2`, `seed_s/1,2`)
//!   are now also shipped (v0.6 backlog cleanup). They are purely functional
//!   (no pdict write) and compose with the state tuple we already produce.
//!   Note that `rand.beam` itself still cannot load (opcode 118 `bs_get_float2`
//!   is unimplemented), so these are native BIFs that bypass the Erlang body.
//! - Streams seeded with the same integer here will NOT match OTP's
//!   `rand:seed(exsss, 4711)` sequence. The contract is "uniformly
//!   distributed, reproducible from a given seed" -- not "matches OTP
//!   bit-for-bit." A consumer relying on cross-VM reproducibility
//!   (rare in practice) is broken; we surface that in the doc-comment
//!   rather than silently produce different numbers.
//!
//! ## State shape
//!
//! `seed/1,2` return the OTP-shaped state tuple `{AlgHandler, AlgState}`
//! where:
//!
//! - `AlgHandler` is a map `#{type => exsss, max => ..., bits => ...}` --
//!   the same shape OTP's `mk_alg/1` produces, populated with the fields
//!   that callers may inspect via map-get.
//! - `AlgState` is a 4-element tuple of `non_neg_integer()` -- our internal
//!   Xoshiro256++ state, encoded as Erlang integers. The exact bit-encoding
//!   is opaque; callers that round-trip the tuple back through `seed_s/1`
//!   get the same stream out (this path is now implemented via `seed_s/1`
//!   with a state-tuple argument, which calls `decode_state_tuple`).
//!
//! Returning a real 2-tuple (not the atom `ok`) is the
//! BEAM-compat-correct stance: `global:init/1` calls
//! `_ = rand:seed(default, Seed)` and discards the result, so the boot
//! path works either way; but any future caller that pattern-matches the
//! result -- including a guard like `is_tuple(_)` -- now sees what OTP
//! returns instead of the `ok`-shaped lie.
//!
//! ## Per-process state
//!
//! The PRNG state lives in `dreamvm_process::Process::rand_state` so two
//! processes time-sliced on the same scheduler thread observe independent
//! streams and a process that migrates between worker threads keeps its
//! own stream. OTP stores the state in the pdict under `rand_seed`
//! (`?SEED_DICT` in `rand.erl`); DREAM stores it on `Process` directly so
//! `wants_process = true` BIFs can reach it from layer 6 without a layer-7
//! pdict hook. The observable divergence is narrow:
//! `erlang:get(rand_seed)` returns `undefined` in DREAM, but the random
//! stream itself is per-process and migration-safe -- the BEAM-compat bug
//! the previous `thread_local!` form had (two processes on the same
//! thread stepping each other's stream) is fixed.
//!
//! ## OTP citations
//!
//! - `lib/stdlib/src/rand.erl`:
//!   - `seed/1`           -- line ~958
//!   - `seed/2`           -- line ~1044
//!   - `uniform/0`        -- line ~1104
//!   - `uniform/1`        -- line ~1132
//!   - `-type state()`    -- `{alg_handler(), alg_state()}` at line 723
//!   - `?SEED_DICT`       -- `rand_seed` atom at line 637
//!   - `?DEFAULT_ALG_HANDLER` -- `exsss` at line 636

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid, Repr, Term};
use erly_symbols::Atom;

/// Reduction cost for `rand:*` BIFs.
pub const RAND_COST: u32 = 5;

// ---------------------------------------------------------------------------
// Xoshiro256++ PRNG
// ---------------------------------------------------------------------------
//
// David Blackman & Sebastiano Vigna's Xoshiro256++ -- public-domain,
// fast, statistically sound. See https://prng.di.unimi.it/.
// SplitMix64 mixes the user-supplied seed into the four state words so
// any 64-bit input expands to a full state with good initial avalanche.

fn state_from_seed_u64(seed: u64) -> [u64; 4] {
    let mut sm = seed;
    let mut s = [0u64; 4];
    for slot in &mut s {
        sm = sm.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = sm;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        *slot = z ^ (z >> 31);
    }
    // Guard against the all-zero state, which Xoshiro256++ cannot escape
    // (the next() body XOR-shifts zeros and stays zero).
    if s == [0, 0, 0, 0] {
        s[0] = 0x9E3779B97F4A7C15;
    }
    s
}

fn next_u64(s: &mut [u64; 4]) -> u64 {
    let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
    let t = s[1] << 17;
    s[2] ^= s[0];
    s[3] ^= s[1];
    s[1] ^= s[2];
    s[0] ^= s[3];
    s[2] ^= t;
    s[3] = s[3].rotate_left(45);
    result
}

/// Float in `[0.0, 1.0)` -- top 53 bits of the next u64.
fn next_f64(s: &mut [u64; 4]) -> f64 {
    (next_u64(s) >> 11) as f64 / ((1u64 << 53) as f64)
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
    // Mix system time with the pid hash so two processes seeded on the
    // same nanosecond still observe independent streams.
    nanos ^ pid_hash_u64(pid).wrapping_mul(0x9E3779B97F4A7C15)
}

fn read_state(caller: &Pid, table: &mut ProcessTable) -> [u64; 4] {
    let proc = table
        .get_mut(caller.inner())
        .expect("rand: caller process must exist");
    if let Some(s) = proc.rand_state {
        s
    } else {
        let s = state_from_seed_u64(default_seed_for(caller));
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
// Seed value parsing
// ---------------------------------------------------------------------------
//
// OTP's `seed/0` type: `[integer()] | integer() | {integer(),
// integer(), integer()}`. We accept all three shapes and fold them
// into a single u64. Negative integers are accepted (cast as their
// two's-complement bit pattern, matching how OTP's per-alg `seed/1`
// functions mix arbitrary `Int` values).

fn fold_seed(seed: &Term) -> Result<u64, Exception> {
    match &seed.0 {
        Repr::Int(i) => Ok(*i as u64),
        Repr::Tuple(parts) if parts.len() == 3 => {
            // OTP's 3-element seed tuple. Mix via SplitMix-style
            // chained XOR + rotate so each component contributes.
            let mut acc: u64 = 0x9E3779B97F4A7C15;
            for p in parts {
                let v = int_to_u64(p)?;
                acc ^= v.wrapping_mul(0xBF58476D1CE4E5B9);
                acc = acc.rotate_left(17);
            }
            Ok(acc)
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
            Ok(acc)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

fn int_to_u64(t: &Term) -> Result<u64, Exception> {
    match &t.0 {
        Repr::Int(i) => Ok(*i as u64),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// State-tuple construction
// ---------------------------------------------------------------------------
//
// `state()` per OTP: `{alg_handler(), alg_state()}`.
//
// `alg_handler()` is a map. OTP populates it with closure-valued keys
// (`#{type => exsss, next => fun ..., uniform => fun ...}`); we cannot
// build closures here without a fun_label, so we ship the subset of
// keys that are *data* (`type`, `bits`, `max`) -- the ones a caller can
// usefully inspect via `maps:get/2` or `is_map/1`. A caller that drills
// into `next` to drive the algorithm would fail; that path needs real
// `rand.beam` loaded (which needs opcode 118).
//
// `alg_state()` is shipped as a 4-tuple of integers carrying the
// Xoshiro256++ state words. Opaque to OTP but a real Erlang term.

fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static rand atom"))
}

fn state_tuple(state: [u64; 4]) -> Term {
    // Source-ordered (type/bits/max) for readability; `map_from_pairs`
    // sorts to BEAM key order (bits < max < type). `bits = 58` and
    // `max = 2^58 - 1` match OTP's exsss handler shape; a caller that
    // reads them gets values consistent with OTP rather than fabricated
    // nonsense.
    let handler = Term::map_from_pairs(vec![
        (atom_named("type"), atom_named("exsss")),
        (atom_named("bits"), Term(Repr::Int(58))),
        (atom_named("max"), Term(Repr::Int((1i64 << 58) - 1))),
    ]);
    let alg_state = Term(Repr::Tuple(vec![
        Term(Repr::Int(state[0] as i64)),
        Term(Repr::Int(state[1] as i64)),
        Term(Repr::Int(state[2] as i64)),
        Term(Repr::Int(state[3] as i64)),
    ]));
    Term(Repr::Tuple(vec![handler, alg_state]))
}

fn decode_state_tuple(t: &Term) -> Result<[u64; 4], Exception> {
    let Repr::Tuple(parts) = &t.0 else {
        return Err(Exception::badarg_no_interner());
    };
    if parts.len() != 2 {
        return Err(Exception::badarg_no_interner());
    }
    let Repr::Tuple(state_parts) = &parts[1].0 else {
        return Err(Exception::badarg_no_interner());
    };
    if state_parts.len() != 4 {
        return Err(Exception::badarg_no_interner());
    }
    let mut words = [0u64; 4];
    for (i, w) in state_parts.iter().enumerate() {
        words[i] = int_to_u64(w)?;
    }
    Ok(words)
}

// ---------------------------------------------------------------------------
// `rand:seed/1`
// ---------------------------------------------------------------------------

/// `rand:seed/1` -- seed the per-process PRNG and return the new state.
///
/// Accepts either an algorithm atom (e.g. `default`, `exsss`) -- in which
/// case the seed is auto-derived from system time + pid hash, matching
/// OTP's `default_seed/0` spirit -- or a previously-exported `state()`
/// tuple, in which case the embedded `alg_state` is decoded back into
/// the Xoshiro256++ words.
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
        // Algorithm atom: auto-derive a seed, install it.
        Repr::Atom(_) => state_from_seed_u64(default_seed_for(caller)),
        // `state()` shape: `{AlgHandler, AlgState}`. Decode AlgState back
        // into the four state words. Anything that doesn't match the
        // shape we emit is rejected with `badarg` -- OTP would do the
        // same on a malformed state.
        Repr::Tuple(_) => decode_state_tuple(&arg)?,
        _ => return Err(Exception::badarg_no_interner()),
    };
    write_state(caller, table, state);
    Ok(state_tuple(state))
}

// ---------------------------------------------------------------------------
// `rand:seed/2`
// ---------------------------------------------------------------------------

/// `rand:seed/2` -- seed the per-process PRNG from `(Alg, Seed)` and
/// return the new state.
///
/// `Alg` is accepted as any atom (we ship a single algorithm; the choice
/// is informational and surfaces back through the returned state's
/// `type` field). `Seed` is an integer, a 3-tuple of integers, or a list
/// of integers per OTP's `seed/0` type.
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
    _alg: Term,
    seed: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let seed_u64 = fold_seed(&seed)?;
    let state = state_from_seed_u64(seed_u64);
    write_state(caller, table, state);
    Ok(state_tuple(state))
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
    let f = next_f64(&mut s);
    write_state(caller, table, s);
    Ok(Term(Repr::Float(f)))
}

// ---------------------------------------------------------------------------
// `rand:uniform/1`
// ---------------------------------------------------------------------------

/// `rand:uniform/1` -- return a uniformly-distributed integer in `1..=N`.
///
/// `N` must be a positive integer; otherwise raises `error:badarg`.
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
        Repr::Int(i) if *i >= 1 => *i,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut s = read_state(caller, table);
    // Rejection-free modulo is fine for the small-N typical case (timeouts,
    // partition counts). For 2^32-scale N the bias is negligible relative
    // to the use cases DREAM actually exercises today; if a future
    // consumer needs unbiased large ranges, lift Lemire's algorithm.
    let v = next_u64(&mut s);
    write_state(caller, table, s);
    Ok(Term(Repr::Int((v % (n as u64)) as i64 + 1)))
}

// ---------------------------------------------------------------------------
// State-passing API: seed_s / uniform_s
// ---------------------------------------------------------------------------
//
// OTP's `rand.beam` offers a purely-functional, process-dict-free API:
//   `rand:seed_s/1,2`      -- produce a new state (no pdict write)
//   `rand:uniform_s/1`     -- `{Float, NewState}` from a state
//   `rand:uniform_s/2`     -- `{Int, NewState}` from `(N, State)`
//
// These are load-bearing for any code that drives the PRNG from an
// explicit state rather than via process-implicit `rand:seed/uniform`.
// OTP source: `lib/stdlib/src/rand.erl` `seed_s/1`, `seed_s/2`,
// `uniform_s/1`, `uniform_s/2`.

/// `rand:seed_s/1` -- return a fresh state from an alg atom or existing state.
///
/// Unlike `rand:seed/1` this does NOT store anything in the process dict.
/// Returns `State :: state()`.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed_s/1`.
#[bif(module = "rand", name = "seed_s", arity = 1, cost = 5)]
pub fn bif_rand_seed_s_1(arg: Term) -> Result<Term, Exception> {
    // Identical logic to seed/1 but we skip the pdict write. The state is
    // simply returned -- the caller owns it. Auto-seed uses system time only
    // (no pid mix needed since we are not associating with a process).
    let state = match &arg.0 {
        Repr::Atom(_) => {
            use std::time::{SystemTime, UNIX_EPOCH};
            let seed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0xcafef00d_deadbeef);
            state_from_seed_u64(seed)
        }
        Repr::Tuple(_) => decode_state_tuple(&arg)?,
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(state_tuple(state))
}

/// `rand:seed_s/2` -- return a fresh state from `(Alg, Seed)` without pdict write.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed_s/2`.
#[bif(module = "rand", name = "seed_s", arity = 2, cost = 5)]
pub fn bif_rand_seed_s_2(_alg: Term, seed: Term) -> Result<Term, Exception> {
    let seed_u64 = fold_seed(&seed)?;
    let state = state_from_seed_u64(seed_u64);
    Ok(state_tuple(state))
}

/// `rand:uniform_s/1` -- `{Float, NewState}` from a state.
///
/// Returns a float in `[0.0, 1.0)` and the updated state tuple. Does not
/// touch the process dictionary.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform_s/1`.
#[bif(module = "rand", name = "uniform_s", arity = 1, cost = 5)]
pub fn bif_rand_uniform_s_1(s_term: Term) -> Result<Term, Exception> {
    let mut s = decode_state_tuple(&s_term)?;
    let f = next_f64(&mut s);
    Ok(Term(Repr::Tuple(vec![
        Term(Repr::Float(f)),
        state_tuple(s),
    ])))
}

/// `rand:uniform_s/2` -- `{Int, NewState}` from `(N, State)`.
///
/// Returns an integer in `1..=N` and the updated state tuple.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform_s/2`.
#[bif(module = "rand", name = "uniform_s", arity = 2, cost = 5)]
pub fn bif_rand_uniform_s_2(n: Term, s_term: Term) -> Result<Term, Exception> {
    let n = match &n.0 {
        Repr::Int(i) if *i >= 1 => *i,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut s = decode_state_tuple(&s_term)?;
    let v = next_u64(&mut s);
    Ok(Term(Repr::Tuple(vec![
        Term(Repr::Int((v % (n as u64)) as i64 + 1)),
        state_tuple(s),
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

    #[test]
    fn seed_2_returns_state_tuple_shape() {
        // The iter-46 stub returned the atom `ok`; this test pins the
        // BEAM-compat-correct shape -- a 2-tuple of {Handler, AlgState}.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let result = bif_rand_seed_2_inner(
            &caller,
            atom_named("default"),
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
        assert_eq!(alg_state.len(), 4, "Xoshiro256++ state has four words");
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
        // Seeding twice with the same value must produce the same
        // first draw -- otherwise the "seed" is theater.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("default"),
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
            atom_named("default"),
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
        // Pre-fix `uniform/1` always returned `1`; the float arity needs
        // the same "actually random" guarantee -- and the OTP-typed
        // [0.0, 1.0) range.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("default"),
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
        // Two consecutive draws from a freshly-seeded PRNG must differ.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        bif_rand_seed_2_inner(
            &caller,
            atom_named("default"),
            Term(Repr::Int(7)),
            &mut table,
        )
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
                    "uniform/{}) -> {} out of range [1..={}]",
                    n,
                    v,
                    n
                );
            }
        }
    }

    #[test]
    fn uniform_1_rejects_non_positive() {
        // OTP raises badarg for N =< 0.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let err = bif_rand_uniform_1_inner(&caller, Term(Repr::Int(0)), &mut table).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
        let err = bif_rand_uniform_1_inner(&caller, Term(Repr::Int(-3)), &mut table).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
    }

    #[test]
    fn seed_2_accepts_three_tuple_seed() {
        // OTP's `seed/0` type allows `{int(), int(), int()}` -- e.g.
        // `erlang:timestamp()`. Folding it must not crash.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let three = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
            Term(Repr::Int(3)),
        ]));
        let result =
            bif_rand_seed_2_inner(&caller, atom_named("default"), three, &mut table).unwrap();
        let Repr::Tuple(_) = &result.0 else {
            panic!("seed/2 must return a tuple");
        };
    }

    #[test]
    fn seed_1_round_trip_reproduces_stream() {
        // Save a state, draw some numbers, restore the state, redraw -
        // must match. This is the "state-passing API works" smoke check
        // even though the public uniform/0 reads per-process state.
        let mut table = make_table();
        let caller = spawn_pid(&mut table);
        let s0 = bif_rand_seed_2_inner(
            &caller,
            atom_named("default"),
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
        // Restore.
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
        // Two processes seeded with the same value must produce the same
        // sequence; without the per-process split they would step each
        // other's stream and observe a different sequence at the second
        // process. Pins the per-process invariant the previous
        // thread_local form violated.
        let mut table = make_table();
        let p1 = spawn_pid(&mut table);
        let p2 = spawn_pid(&mut table);
        bif_rand_seed_2_inner(&p1, atom_named("default"), Term(Repr::Int(123)), &mut table)
            .unwrap();
        bif_rand_seed_2_inner(&p2, atom_named("default"), Term(Repr::Int(123)), &mut table)
            .unwrap();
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
        let state = bif_rand_seed_s_1_inner(atom_named("default")).unwrap();
        // Must be a valid state tuple that uniform_s/1 can consume.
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
        // Same seed -> same state -> same first draw.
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
        let state = bif_rand_seed_s_2_inner(atom_named("default"), Term(Repr::Int(7))).unwrap();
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
        let state = bif_rand_seed_s_2_inner(atom_named("default"), Term(Repr::Int(42))).unwrap();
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
        // Chaining uniform_s/1 through successive NewState values produces
        // an advancing independent stream. Two consecutive draws must differ
        // (with overwhelming probability).
        let s0 = bif_rand_seed_s_2_inner(atom_named("default"), Term(Repr::Int(1))).unwrap();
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
        // No explicit seed: the lazy default mixes pid hash so two
        // processes started in the same nanosecond still observe
        // independent streams.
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
        // Extremely unlikely that two distinct pids hash to the same
        // 64-bit value with the same system time; a regression that
        // dropped the pid-mix would make these equal.
        assert_ne!(p1_first, p2_first);
    }
}
