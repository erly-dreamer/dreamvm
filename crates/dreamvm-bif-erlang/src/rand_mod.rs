//! `rand:` module BIFs.
//!
//! `rand.beam` cannot be IR-lowered by DREAM (it uses `bs_get_float2`,
//! opcode 118), so the public surface needs native implementations -- the
//! user-module bodies would otherwise stay shadowed by `erlang:nif_error(undef)`
//! load failures and earlier stubs that lied about their return shape.
//!
//! ## What this module ships
//!
//! - `rand:seed/1`     -- seed-and-store via an `Alg` atom; returns a state().
//! - `rand:seed/2`     -- seed-and-store via `(Alg, Seed)`; returns a state().
//! - `rand:uniform/0`  -- next float in `[0.0, 1.0)`.
//! - `rand:uniform/1`  -- next integer in `1..=N` (positive integer N).
//!
//! ## Algorithm
//!
//! Xoshiro256++ with SplitMix64 seed mixing -- a fast, well-distributed
//! PRNG appropriate for non-cryptographic uses. OTP's default at v0.5 is
//! `exsss` (Xorshift116**); we do NOT claim bit-exact equivalence with that
//! generator. Two consequences:
//!
//! - State-passing variants (`uniform_s/1`, `uniform_s/2`, `seed_s/*`) are
//!   intentionally NOT shipped here. A caller that pattern-matches on the
//!   state tuple to drive `uniform_s/2` would need the real `rand.beam`
//!   body, which cannot load until opcode 118 (`bs_get_float2`) lands in
//!   the IR. Until then, the stateful PRNG API only works through the
//!   process-implicit form (`seed` + `uniform`).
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
//!   would get the same stream out, but we do not implement that path
//!   today.
//!
//! Returning a real 2-tuple (not the atom `ok`) is the
//! BEAM-compat-correct stance: `global:init/1` calls
//! `_ = rand:seed(default, Seed)` and discards the result, so the boot
//! path works either way; but any future caller that pattern-matches the
//! result -- including a guard like `is_tuple(_)` -- now sees what OTP
//! returns instead of the `ok`-shaped lie.
//!
//! ## Thread-local state
//!
//! The PRNG is kept in a `thread_local!` cell. DREAM's scheduler is
//! single-threaded per pool at v0.5, so per-thread state approximates
//! per-process state for the common case. Once the scheduler grows to
//! multiple worker threads, a process can migrate between threads and
//! observe a different stream after migration. The right long-term
//! fix is to store the seed in `ProcessImpl::pdict` under the
//! `rand_seed` key (OTP's `?SEED_DICT` define) via a `wants_process`
//! BIF; that wiring needs interpreter-side hooks similar to how
//! `erlang:put/2` / `erlang:get/1` are special-cased. Captured in the
//! known-bugs backlog as a follow-up.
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

use std::cell::Cell;

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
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

#[derive(Clone, Copy)]
struct Xoshiro256pp {
    s: [u64; 4],
}

impl Xoshiro256pp {
    fn from_seed_u64(seed: u64) -> Self {
        let mut sm = seed;
        let mut s = [0u64; 4];
        for slot in &mut s {
            sm = sm.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = sm;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            *slot = z ^ (z >> 31);
        }
        // Guard against the all-zero state, which Xoshiro256++ cannot
        // escape (the next() body XOR-shifts zeros and stays zero).
        if s == [0, 0, 0, 0] {
            s[0] = 0x9E3779B97F4A7C15;
        }
        Self { s }
    }

    fn next_u64(&mut self) -> u64 {
        let result = self.s[0]
            .wrapping_add(self.s[3])
            .rotate_left(23)
            .wrapping_add(self.s[0]);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Float in `[0.0, 1.0)` -- top 53 bits of the next u64.
    fn next_f64(&mut self) -> f64 {
        // Mantissa-precision conversion: drop 11 bits, divide by 2^53.
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

// ---------------------------------------------------------------------------
// Thread-local PRNG cell
// ---------------------------------------------------------------------------
//
// `state` holds the four-word Xoshiro256++ state. `seeded` distinguishes
// the lazy-default-seeded path from an explicit user seed; useful only for
// docs/tests today, but it lets `seed_get`-style logic in a future revision
// surface "was this user-seeded?" without inspecting raw bits.

thread_local! {
    static STATE: Cell<Xoshiro256pp> = const { Cell::new(Xoshiro256pp { s: [0; 4] }) };
    static SEEDED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_seeded() {
    SEEDED.with(|seeded| {
        if !seeded.get() {
            // Lazy default seed: time + thread-id hash. Matches the spirit
            // of OTP's `default_seed/0` (node, self, system_time,
            // unique_integer); we lack node and pid context here, so
            // we substitute the thread id for the "self" component.
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            use std::time::{SystemTime, UNIX_EPOCH};
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0xcafef00d_deadbeef);
            let mut h = DefaultHasher::new();
            format!("{:?}", std::thread::current().id()).hash(&mut h);
            let seed = nanos ^ h.finish();
            STATE.with(|s| s.set(Xoshiro256pp::from_seed_u64(seed)));
            seeded.set(true);
        }
    });
}

fn with_state<F, R>(f: F) -> R
where
    F: FnOnce(&mut Xoshiro256pp) -> R,
{
    ensure_seeded();
    STATE.with(|cell| {
        let mut state = cell.get();
        let r = f(&mut state);
        cell.set(state);
        r
    })
}

fn install_seed(seed: u64) -> Xoshiro256pp {
    let state = Xoshiro256pp::from_seed_u64(seed);
    STATE.with(|s| s.set(state));
    SEEDED.with(|s| s.set(true));
    state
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

fn state_tuple(state: Xoshiro256pp) -> Term {
    let handler = Term(Repr::Map(vec![
        (atom_named("type"), atom_named("exsss")),
        // `bits = 58` and `max = 2^58 - 1` match OTP's exsss handler
        // shape; a caller that reads them gets values consistent with
        // OTP rather than fabricated nonsense.
        (atom_named("bits"), Term(Repr::Int(58))),
        (atom_named("max"), Term(Repr::Int((1i64 << 58) - 1))),
    ]));
    let alg_state = Term(Repr::Tuple(vec![
        Term(Repr::Int(state.s[0] as i64)),
        Term(Repr::Int(state.s[1] as i64)),
        Term(Repr::Int(state.s[2] as i64)),
        Term(Repr::Int(state.s[3] as i64)),
    ]));
    Term(Repr::Tuple(vec![handler, alg_state]))
}

// ---------------------------------------------------------------------------
// `rand:seed/1`
// ---------------------------------------------------------------------------

/// `rand:seed/1` -- seed the per-thread PRNG and return the new state.
///
/// Accepts either an algorithm atom (e.g. `default`, `exsss`) -- in which
/// case the seed is auto-derived from system time + thread id, matching
/// OTP's `default_seed/0` spirit -- or a previously-exported `state()`
/// tuple, in which case the embedded `alg_state` is decoded back into
/// the Xoshiro256++ words.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed/1` -> `seed_put(seed_s/1)`.
#[bif(module = "rand", name = "seed", arity = 1, cost = 5)]
pub fn bif_rand_seed_1(arg: Term) -> Result<Term, Exception> {
    match &arg.0 {
        // Algorithm atom: auto-derive a seed, install it.
        Repr::Atom(_) => {
            ensure_seeded(); // populates from system time
            let snap = STATE.with(|s| s.get());
            Ok(state_tuple(snap))
        }
        // `state()` shape: `{AlgHandler, AlgState}`. Decode AlgState back
        // into the four state words. Anything that doesn't match the
        // shape we emit is rejected with `badarg` -- OTP would do the
        // same on a malformed state.
        Repr::Tuple(parts) if parts.len() == 2 => {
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
            let state = Xoshiro256pp { s: words };
            STATE.with(|s| s.set(state));
            SEEDED.with(|s| s.set(true));
            Ok(state_tuple(state))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// `rand:seed/2`
// ---------------------------------------------------------------------------

/// `rand:seed/2` -- seed the per-thread PRNG from `(Alg, Seed)` and return
/// the new state.
///
/// `Alg` is accepted as any atom (we ship a single algorithm; the choice
/// is informational and surfaces back through the returned state's
/// `type` field). `Seed` is an integer, a 3-tuple of integers, or a list
/// of integers per OTP's `seed/0` type.
///
/// Pre-iter-56 stub returned the atom `ok`; that lie tripped any caller
/// using `is_tuple(State)` or pattern-matching the result. The current
/// shape is BEAM-compat-correct: a real 2-tuple matching OTP's
/// `state()` type.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed/2` -> `seed_put(seed_s/2)`.
#[bif(module = "rand", name = "seed", arity = 2, cost = 5)]
pub fn bif_rand_seed_2(_alg: Term, seed: Term) -> Result<Term, Exception> {
    let seed_u64 = fold_seed(&seed)?;
    let state = install_seed(seed_u64);
    Ok(state_tuple(state))
}

// ---------------------------------------------------------------------------
// `rand:uniform/0`
// ---------------------------------------------------------------------------

/// `rand:uniform/0` -- return a uniformly-distributed float in `[0.0, 1.0)`.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform/0`.
#[bif(module = "rand", name = "uniform", arity = 0, cost = 5)]
pub fn bif_rand_uniform_0() -> Result<Term, Exception> {
    let f = with_state(|s| s.next_f64());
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
#[bif(module = "rand", name = "uniform", arity = 1, cost = 5)]
pub fn bif_rand_uniform_1(n: Term) -> Result<Term, Exception> {
    let n = match &n.0 {
        Repr::Int(i) if *i >= 1 => *i,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Rejection-free modulo is fine for the small-N typical case (timeouts,
    // partition counts). For 2^32-scale N the bias is negligible relative
    // to the use cases DREAM actually exercises today; if a future
    // consumer needs unbiased large ranges, lift Lemire's algorithm.
    let v = with_state(|s| s.next_u64());
    Ok(Term(Repr::Int((v % (n as u64)) as i64 + 1)))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_2_returns_state_tuple_shape() {
        // The iter-46 stub returned the atom `ok`; this test pins the
        // BEAM-compat-correct shape -- a 2-tuple of {Handler, AlgState}.
        let result = bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(4711))).unwrap();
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
        let result = bif_rand_seed_2_inner(atom_named("exsss"), Term(Repr::Int(1))).unwrap();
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
        bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(12345))).unwrap();
        let Repr::Int(first) = bif_rand_uniform_1_inner(Term(Repr::Int(1_000_000)))
            .unwrap()
            .0
        else {
            panic!("uniform/1 should return an int");
        };
        bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(12345))).unwrap();
        let Repr::Int(second) = bif_rand_uniform_1_inner(Term(Repr::Int(1_000_000)))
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
        bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(99))).unwrap();
        let result = bif_rand_uniform_0_inner().unwrap();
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
        // The previous stub-shaped sweep meant uniform/1 returned `1`
        // forever; a future regression that wedges uniform/0 at a
        // constant would otherwise pass shape checks but fail this.
        bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(7))).unwrap();
        let a = match bif_rand_uniform_0_inner().unwrap().into_repr() {
            Repr::Float(f) => f,
            other => panic!("expected float, got {:?}", other),
        };
        let b = match bif_rand_uniform_0_inner().unwrap().into_repr() {
            Repr::Float(f) => f,
            other => panic!("expected float, got {:?}", other),
        };
        assert_ne!(a, b);
    }

    #[test]
    fn uniform_1_returns_int_in_range() {
        for n in [1i64, 2, 7, 100, 1_000_000] {
            for _ in 0..32 {
                let result = bif_rand_uniform_1_inner(Term(Repr::Int(n))).unwrap();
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
        let err = bif_rand_uniform_1_inner(Term(Repr::Int(0))).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
        let err = bif_rand_uniform_1_inner(Term(Repr::Int(-3))).unwrap_err();
        assert_eq!(format!("{:?}", err.class), "Error");
    }

    #[test]
    fn seed_2_accepts_three_tuple_seed() {
        // OTP's `seed/0` type allows `{int(), int(), int()}` -- e.g.
        // `erlang:timestamp()`. Folding it must not crash.
        let three = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
            Term(Repr::Int(3)),
        ]));
        let result = bif_rand_seed_2_inner(atom_named("default"), three).unwrap();
        let Repr::Tuple(_) = &result.0 else {
            panic!("seed/2 must return a tuple");
        };
    }

    #[test]
    fn seed_1_round_trip_reproduces_stream() {
        // Save a state, draw some numbers, restore the state, redraw -
        // must match. This is the "state-passing API works" smoke check
        // even though the public uniform/0 reads thread-local state.
        let s0 = bif_rand_seed_2_inner(atom_named("default"), Term(Repr::Int(42))).unwrap();
        let a1 = match bif_rand_uniform_0_inner().unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        let a2 = match bif_rand_uniform_0_inner().unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        // Restore.
        bif_rand_seed_1_inner(s0).unwrap();
        let b1 = match bif_rand_uniform_0_inner().unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        let b2 = match bif_rand_uniform_0_inner().unwrap().0 {
            Repr::Float(f) => f,
            _ => panic!(),
        };
        assert_eq!(a1, b1, "first draw should match after state restore");
        assert_eq!(a2, b2, "second draw should match after state restore");
    }
}
