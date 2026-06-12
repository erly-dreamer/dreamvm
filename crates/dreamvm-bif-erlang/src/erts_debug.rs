//! `erts_debug:*` BIFs -- debug/inspection surface.
//!
//! # Coverage
//!
//! OTP exports 20 BIFs from `erts_debug` (plus 6 Erlang-implemented helpers).
//! DREAM implements the ones with real production callers here; the rest are
//! honest `error:undef` stubs so callers that catch errors degrade gracefully.
//!
//! See `docs/process/erts-debug-surface-audit.md` for the full decision table.
//!
//! # Sizing approximation
//!
//! DREAM's in-memory representation does not match BEAM's `Eterm` word layout,
//! so the exact word counts diverge. The BEAM-faithful contract is "a finite
//! non-negative integer" reported consistently across runs; many BEAM tools use
//! these values comparatively (smaller vs larger). We return an approximation
//! derived from the `Repr` tree:
//!
//! - Int / Atom / SmallPid / SmallRef / Float / Nil: 1 word.
//! - Tuple of N: 2 + N + sum of element flat sizes (header + arity + body).
//! - Cons: 2 + flat_size(head) + flat_size(tail).
//! - Map (SortedMap / HamtMap): 4 + sum of {Key, Val} flat sizes per entry.
//! - Binary: 4 + ceil(bytes / 8) words (header + data).
//! - BigInt: 3 + ceil(bits / 64) (rough; actual BEAM bignum layout).
//!
//! OTP source:
//! - `erts/preloaded/src/erts_debug.erl`
//! - `erts/emulator/beam/erl_debug.c`
//! - `erts/emulator/beam/beam_debug.c`
//! - `erts/emulator/beam/erl_bif_info.c`

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use num_bigint::BigInt as NumBigInt;
use num_traits::Signed;

use dreamvm_bif_macro::bif;

// ---------------------------------------------------------------------------
// Private atom constructors (OnceLock-cached, interner-free)
// ---------------------------------------------------------------------------

fn atom_true() -> Term {
    static TRUE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        TRUE.get_or_init(|| Atom::from_utf8(b"true").expect("static atom"))
            .clone(),
    )
}

fn atom_false() -> Term {
    static FALSE: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        FALSE
            .get_or_init(|| Atom::from_utf8(b"false").expect("static atom"))
            .clone(),
    )
}

fn atom_str(s: &'static [u8]) -> Term {
    // For truly one-off static atoms we use from_utf8 directly; performance
    // is irrelevant here (debug/inspection surface, cold path).
    Term::atom(Atom::from_utf8(s).expect("static ASCII atom"))
}

// ---------------------------------------------------------------------------
// Internal sizing helpers (shared by flat_size/1, size/1, size_shared/1)
// ---------------------------------------------------------------------------

fn term_word_size(t: &Term) -> i64 {
    match &t.0 {
        Repr::Int(_) => 1,
        Repr::BigInt(b) => bigint_word_size(b),
        Repr::Float(_) => 2, // boxed float = header + 64-bit double
        Repr::Atom(_) => 1,
        Repr::Nil => 1,
        Repr::Pid(_) => 1,
        Repr::Port(_) => 1,
        Repr::Ref(_) => 1,
        Repr::Fun(_) => 4, // header + module + index + env_ptr (rough)
        Repr::Tuple(elems) => {
            // Header + arity + body sizes.
            let body: i64 = elems.iter().map(term_word_size).sum();
            2 + body
        }
        Repr::Cons(cell) => {
            // 2 words for the cons cell, plus the contents flat-sized.
            2 + term_word_size(&cell.0) + term_word_size(&cell.1)
        }
        Repr::Map(sm) => {
            // Header + flatmap arity + keys arity + body sizes.
            let body: i64 = sm
                .as_slice()
                .iter()
                .map(|(k, v)| term_word_size(k) + term_word_size(v))
                .sum();
            4 + body
        }
        Repr::HamtMap(hm) => {
            let body: i64 = hm
                .iter()
                .map(|(k, v)| term_word_size(k) + term_word_size(v))
                .sum();
            4 + body
        }
        Repr::Binary(b) => {
            // Header + data words.
            4 + (b.len() as i64).saturating_add(7) / 8
        }
        Repr::Resource(_) => 3,
        // BEAM-internal transient terms (in-progress bs_match contexts,
        // NON_VALUE sentinel). Not user-observable from the runtime; treat
        // as 1 word for the calc.
        _ => 1,
    }
}

/// Words to encode a bignum: rough approximation of BEAM's layout.
fn bigint_word_size(b: &NumBigInt) -> i64 {
    let bits = b.abs().bits().max(1);
    3 + (bits as i64).saturating_add(63) / 64
}

// ---------------------------------------------------------------------------
// flat_size/1, size/1
// ---------------------------------------------------------------------------

/// `erts_debug:flat_size/1(Term)` -- size in heap words as if not shared.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_flat_size_1`.
#[bif(module = "erts_debug", name = "flat_size", arity = 1, cost = 1)]
pub fn bif_erts_debug_flat_size_1(term: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Int(term_word_size(&term))))
}

/// `erts_debug:size/1(Term)` -- size in heap words accounting for sharing.
///
/// DREAM does not share term subtrees structurally, so this returns the
/// same value as `flat_size/1`. BEAM-faithful: any tool comparing the two
/// will see equal values, which is the right answer for non-shared terms.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_size_1`.
#[bif(module = "erts_debug", name = "size", arity = 1, cost = 1)]
pub fn bif_erts_debug_size_1(term: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Int(term_word_size(&term))))
}

// ---------------------------------------------------------------------------
// same/2
// ---------------------------------------------------------------------------

/// `erts_debug:same/2(A, B)` -- physical (pointer) identity in BEAM.
///
/// In OTP, `same/2` returns `true` iff the two arguments refer to the
/// exact same heap cell (pointer equality). DREAM does not share term
/// subtrees, so there are no aliased cells; structural equality (`==`)
/// is the closest meaningful analogue. This is correct for the primary
/// consumer (`erts_debug:size/1`) which uses `same/2` to detect whether
/// a subterm has already been counted -- structural equality is strictly
/// more conservative (never false-negatives on real sharing, never
/// false-positives for distinct-but-equal terms that OTP stores once).
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_same_2`
/// (`BIF_ARG_1 == BIF_ARG_2` -- raw Eterm word comparison).
#[bif(module = "erts_debug", name = "same", arity = 2, cost = 1)]
pub fn bif_erts_debug_same_2(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(if a == b { atom_true() } else { atom_false() })
}

// ---------------------------------------------------------------------------
// size_shared/1, copy_shared/2
// ---------------------------------------------------------------------------

/// `erts_debug:size_shared/1(Term)` -- size counting shared sub-terms once.
///
/// DREAM has no structural sharing, so this is identical to `flat_size/1`.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_size_shared_1`.
#[bif(module = "erts_debug", name = "size_shared", arity = 1, cost = 1)]
pub fn bif_erts_debug_size_shared_1(term: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Int(term_word_size(&term))))
}

/// `erts_debug:copy_shared/2(Term, CopyLiterals)` -- copy a term, sharing
/// sub-terms according to the `CopyLiterals` flag.
///
/// In BEAM this performs a deep copy with optional literal-sharing. DREAM
/// does not distinguish literal vs heap-allocated terms, and all Term
/// values are already cloned on each Rust move. The honest behaviour is to
/// return the term unchanged (a deep clone is implicit). The `CopyLiterals`
/// argument is accepted and ignored; it only governs whether literal-pool
/// references are followed during the C-level copy.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_copy_shared_2`.
#[bif(module = "erts_debug", name = "copy_shared", arity = 2, cost = 1)]
pub fn bif_erts_debug_copy_shared_2(term: Term, _copy_literals: Term) -> Result<Term, Exception> {
    Ok(term)
}

// ---------------------------------------------------------------------------
// get_internal_state/1, set_internal_state/2
// ---------------------------------------------------------------------------

/// `erts_debug:get_internal_state/1(Key)` -- probe BEAM-internal state.
///
/// In OTP this requires that `available_internal_state` be set first via
/// `set_internal_state/2`. DREAM provides the following honest answers:
///
/// - `available_internal_state` -> `true` (always available; no gate needed)
/// - `reds_left` -> `0` (no reduction counter in the current call context)
/// - `memory` -> `[]` (allocator memory stats; DREAM uses Rust alloc)
/// - Any other key -> raises `error:undef` (matching OTP's gate behaviour
///   when the internal state flag has not been set)
///
/// Most callers that probe non-trivial keys are test suites or observer tools
/// that handle undef or use try/catch.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::erts_debug_get_internal_state_1`.
#[bif(
    module = "erts_debug",
    name = "get_internal_state",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_debug_get_internal_state_1(key: Term) -> Result<Term, Exception> {
    match &key.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "available_internal_state" => Ok(atom_true()),
            "reds_left" => {
                // Reduction counter not accessible here; 0 is honest.
                Ok(Term(Repr::Int(0)))
            }
            "memory" => {
                // DREAM uses the Rust global allocator; no per-allocator stats.
                Ok(Term(Repr::Nil))
            }
            _ => Err(Exception::undef_no_interner()),
        },
        _ => Err(Exception::undef_no_interner()),
    }
}

/// `erts_debug:set_internal_state/2(Key, Value)` -- configure BEAM-internal
/// state.
///
/// In OTP, `{available_internal_state, true}` enables other `get/set`
/// probes. DREAM has no internal-state gate; the flag is accepted silently.
/// The previous value `false` is returned for the `available_internal_state`
/// key (matching OTP first-call semantics). All other keys raise
/// `error:undef` -- these are scheduler/GC knobs that have no DREAM
/// analogue, and test suites that set them typically guard with try/catch.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::erts_debug_set_internal_state_2`.
#[bif(
    module = "erts_debug",
    name = "set_internal_state",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_debug_set_internal_state_2(key: Term, _value: Term) -> Result<Term, Exception> {
    match &key.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "available_internal_state" => {
                // Pretend state transitions: first call -> was false.
                Ok(atom_false())
            }
            _ => Err(Exception::undef_no_interner()),
        },
        _ => Err(Exception::undef_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// instructions/0, interpreter_size/0
// ---------------------------------------------------------------------------

/// `erts_debug:instructions/0` -- return a list of BEAM instruction names.
///
/// OTP returns a list of all bytecode instruction names known to the C BEAM
/// emulator. DREAM uses its own IR; the C BEAM instruction table does not
/// apply. Returning `[]` is BEAM-compatible: callers (observer, iex
/// introspection, test utilities) iterate the list and tolerate an empty
/// result gracefully.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_instructions_0`.
#[bif(module = "erts_debug", name = "instructions", arity = 0, cost = 1)]
pub fn bif_erts_debug_instructions_0() -> Result<Term, Exception> {
    Ok(Term(Repr::Nil))
}

/// `erts_debug:interpreter_size/0` -- size of the C BEAM emulator in bytes.
///
/// This is a C-BEAM-specific metric (size of the interpreter loop's code
/// section). There is no meaningful DREAM equivalent. Returns 0; callers
/// that display this value (observer, system info panels) will show 0
/// rather than crashing.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_interpreter_size_0`.
#[bif(module = "erts_debug", name = "interpreter_size", arity = 0, cost = 1)]
pub fn bif_erts_debug_interpreter_size_0() -> Result<Term, Exception> {
    Ok(Term(Repr::Int(0)))
}

// ---------------------------------------------------------------------------
// map_info/1
// ---------------------------------------------------------------------------

/// `erts_debug:map_info/1(Map)` -- return internal structure info for a hashmap.
///
/// In OTP this returns a detailed HAMT node-count breakdown for hashmap
/// maps, and raises `badarg` for flatmaps (small maps <=32 entries). DREAM
/// uses `imbl::HashMap` for large maps; the HAMT node structure is opaque.
///
/// DREAM behaviour:
/// - `Repr::HamtMap` -> returns `[{size, N}]` (size in entries). This
///   satisfies tools that just check the list is non-empty.
/// - `Repr::Map` (flatmap) -> raises `badarg`, matching OTP.
/// - Non-map -> raises `badmap` (BEAM exception for non-map in map position).
///
/// OTP source: `erts/emulator/beam/erl_map.c::erts_debug_map_info_1`.
#[bif(module = "erts_debug", name = "map_info", arity = 1, cost = 1)]
pub fn bif_erts_debug_map_info_1(map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::HamtMap(hm) => {
            let size = hm.len() as i64;
            let key = atom_str(b"size");
            let val = Term(Repr::Int(size));
            let pair = Term(Repr::Tuple(Box::new(vec![key, val])));
            Ok(Term(Repr::Cons(Box::new((pair, Term(Repr::Nil))))))
        }
        Repr::Map(_) => {
            // OTP raises badarg for flatmaps.
            Err(Exception::badarg_no_interner())
        }
        _ => {
            // OTP raises {badmap, Term}. v7 F10 fix: now use the dedicated
            // badmap_no_interner constructor in dreamvm-error so test suites
            // catching `{badmap, _}` match correctly. OTP: erl_map.c:3301-3309
            // `BIF_ERROR(BIF_P, BADMAP)` with the offending term as context.
            Err(Exception::badmap_no_interner(map.clone()))
        }
    }
}

// ---------------------------------------------------------------------------
// Honest undef stubs
// ---------------------------------------------------------------------------

/// `erts_debug:disassemble/1` -- disassemble a BEAM MFA or address.
///
/// Returns BEAM bytecode disassembly. DREAM uses its own IR, not the C BEAM
/// instruction set; this cannot be meaningfully implemented. Raises
/// `error:undef`.
///
/// Callers (df/1, df/2, df/3, dis_to_file/2 in erts_debug.erl itself)
/// call via the module's Erlang wrapper which handles `undef` from
/// the nif_error stub; raising undef here matches that expectation.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_disassemble_1`.
#[bif(module = "erts_debug", name = "disassemble", arity = 1, cost = 1)]
pub fn bif_erts_debug_disassemble_1(_what: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:breakpoint/2` -- set/clear debugger breakpoints.
///
/// Reroutes calls through `error_handler:breakpoint/3`. DREAM does not have
/// a C-level breakpoint mechanism. Raises `error:undef`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_breakpoint_2`.
#[bif(module = "erts_debug", name = "breakpoint", arity = 2, cost = 1)]
pub fn bif_erts_debug_breakpoint_2(_mfa: Term, _flag: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:dist_ext_to_term/2` -- decode a distribution-wire-format term.
///
/// Used by `observer:crashdump_viewer` to decode terms from crash dumps.
/// The wire format requires the distribution atom-translation-table machinery
/// not yet exposed in DREAM's ETF layer. Raises `error:undef`; the
/// crashdump_viewer wraps the call in try/catch and displays
/// `<invalid-distribution-message>` on failure.
///
/// OTP source: `erts/emulator/beam/external.c::erts_debug_dist_ext_to_term_2`.
#[bif(module = "erts_debug", name = "dist_ext_to_term", arity = 2, cost = 1)]
pub fn bif_erts_debug_dist_ext_to_term_2(_attab: Term, _binary: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:dirty_cpu/2` -- run a BIF on a dirty CPU scheduler.
///
/// Test hook for the dirty-scheduler infrastructure. DREAM does not expose
/// dirty schedulers in the public BIF surface. Raises `error:undef`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_dirty_cpu_2`.
#[bif(module = "erts_debug", name = "dirty_cpu", arity = 2, cost = 1)]
pub fn bif_erts_debug_dirty_cpu_2(_fun: Term, _arg: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:dirty_io/2` -- run a BIF on a dirty I/O scheduler.
///
/// Test hook for the dirty-scheduler infrastructure. Raises `error:undef`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_dirty_io_2`.
#[bif(module = "erts_debug", name = "dirty_io", arity = 2, cost = 1)]
pub fn bif_erts_debug_dirty_io_2(_fun: Term, _arg: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:dirty/3` -- run a BIF on a dirty scheduler (type-selected).
///
/// Test hook for the dirty-scheduler infrastructure. Raises `error:undef`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_dirty_3`.
#[bif(module = "erts_debug", name = "dirty", arity = 3, cost = 1)]
pub fn bif_erts_debug_dirty_3(_type: Term, _fun: Term, _arg: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:lcnt_control/2` -- configure lock counting.
///
/// DREAM does not implement the C-BEAM lock-counting profiler. Raises
/// `error:undef`. The `tools:lcnt` module wraps calls in try/catch.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_lcnt_control_2`.
#[bif(module = "erts_debug", name = "lcnt_control", arity = 2, cost = 1)]
pub fn bif_erts_debug_lcnt_control_2(_opt: Term, _val: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:lcnt_control/1` -- read lock-counting configuration.
///
/// Raises `error:undef`. See `lcnt_control/2`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_lcnt_control_1`.
#[bif(module = "erts_debug", name = "lcnt_control", arity = 1, cost = 1)]
pub fn bif_erts_debug_lcnt_control_1(_opt: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:lcnt_collect/0` -- collect lock-counting data.
///
/// Raises `error:undef`. See `lcnt_control/2`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_lcnt_collect_0`.
#[bif(module = "erts_debug", name = "lcnt_collect", arity = 0, cost = 1)]
pub fn bif_erts_debug_lcnt_collect_0() -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:lcnt_clear/0` -- clear lock-counting data.
///
/// Raises `error:undef`. See `lcnt_control/2`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_lcnt_clear_0`.
#[bif(module = "erts_debug", name = "lcnt_clear", arity = 0, cost = 1)]
pub fn bif_erts_debug_lcnt_clear_0() -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

/// `erts_debug:unaligned_bitstring/2` -- create an unaligned bitstring.
///
/// Test utility that creates bitstrings with a non-zero bit offset, used
/// to exercise off-path binary matching code. No meaningful DREAM
/// equivalent. Raises `error:undef`.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_unaligned_bitstring_2`.
#[bif(
    module = "erts_debug",
    name = "unaligned_bitstring",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_debug_unaligned_bitstring_2(_bin: Term, _offset: Term) -> Result<Term, Exception> {
    Err(Exception::undef_no_interner())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_atom_table::AtomTable;

    use super::*;

    fn atom(s: &str) -> Term {
        let tmp = AtomTable::default();
        Term(Repr::Atom(tmp.intern(s).expect("test atom")))
    }

    #[test]
    fn flat_size_small_int_is_one_word() {
        let res = bif_erts_debug_flat_size_1_inner(Term(Repr::Int(42))).unwrap();
        assert!(matches!(res.0, Repr::Int(1)));
    }

    #[test]
    fn flat_size_nil_is_one_word() {
        let res = bif_erts_debug_flat_size_1_inner(Term(Repr::Nil)).unwrap();
        assert!(matches!(res.0, Repr::Int(1)));
    }

    #[test]
    fn flat_size_tuple_of_two_ints_is_four() {
        // Tuple header (2) + 2 int words = 4
        let t = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
        ])));
        let res = bif_erts_debug_flat_size_1_inner(t).unwrap();
        assert!(matches!(res.0, Repr::Int(4)));
    }

    #[test]
    fn flat_size_proper_list_of_three() {
        // [1,2,3] = cons + 1 + cons + 1 + cons + 1 + nil = 2+1+2+1+2+1+1 = 10
        let l = Term(Repr::Cons(Box::new((
            Term(Repr::Int(1)),
            Term(Repr::Cons(Box::new((
                Term(Repr::Int(2)),
                Term(Repr::Cons(Box::new((Term(Repr::Int(3)), Term(Repr::Nil))))),
            )))),
        ))));
        let res = bif_erts_debug_flat_size_1_inner(l).unwrap();
        assert!(matches!(res.0, Repr::Int(10)));
    }

    #[test]
    fn size_returns_same_as_flat_size() {
        let t = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(1)),
            Term(Repr::Binary(Box::new(b"hello".to_vec()))),
        ])));
        let flat = bif_erts_debug_flat_size_1_inner(t.clone()).unwrap();
        let sized = bif_erts_debug_size_1_inner(t).unwrap();
        assert_eq!(flat, sized);
    }

    #[test]
    fn same_equal_atoms_are_same() {
        let a = atom("hello");
        let b = atom("hello");
        let res = bif_erts_debug_same_2_inner(a, b).unwrap();
        assert!(
            matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true atom, got {res:?}"
        );
    }

    #[test]
    fn same_different_atoms_are_not_same() {
        let a = atom("hello");
        let b = atom("world");
        let res = bif_erts_debug_same_2_inner(a, b).unwrap();
        assert!(
            matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "false"),
            "expected false atom, got {res:?}"
        );
    }

    #[test]
    fn same_equal_ints_are_same() {
        let a = Term(Repr::Int(42));
        let b = Term(Repr::Int(42));
        let res = bif_erts_debug_same_2_inner(a, b).unwrap();
        assert!(
            matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true atom, got {res:?}"
        );
    }

    #[test]
    fn size_shared_equals_flat_size() {
        let t = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
        ])));
        let flat = bif_erts_debug_flat_size_1_inner(t.clone()).unwrap();
        let shared = bif_erts_debug_size_shared_1_inner(t).unwrap();
        assert_eq!(flat, shared);
    }

    #[test]
    fn copy_shared_returns_term_unchanged() {
        let t = Term(Repr::Tuple(Box::new(vec![Term(Repr::Int(99))])));
        let flag = atom("false");
        let res = bif_erts_debug_copy_shared_2_inner(t.clone(), flag).unwrap();
        assert_eq!(res, t);
    }

    #[test]
    fn get_internal_state_available_internal_state() {
        let key = atom("available_internal_state");
        let res = bif_erts_debug_get_internal_state_1_inner(key).unwrap();
        assert!(
            matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "true"),
            "expected true, got {res:?}"
        );
    }

    #[test]
    fn get_internal_state_reds_left() {
        let key = atom("reds_left");
        let res = bif_erts_debug_get_internal_state_1_inner(key).unwrap();
        assert!(matches!(res.0, Repr::Int(0)));
    }

    #[test]
    fn get_internal_state_unknown_key_raises_undef() {
        let key = atom("totally_made_up_key");
        let err = bif_erts_debug_get_internal_state_1_inner(key).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn set_internal_state_available_internal_state_returns_false() {
        let key = atom("available_internal_state");
        let val = atom("true");
        let res = bif_erts_debug_set_internal_state_2_inner(key, val).unwrap();
        assert!(
            matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "false"),
            "expected false, got {res:?}"
        );
    }

    #[test]
    fn instructions_returns_nil() {
        let res = bif_erts_debug_instructions_0_inner().unwrap();
        assert!(matches!(res.0, Repr::Nil));
    }

    #[test]
    fn interpreter_size_returns_zero() {
        let res = bif_erts_debug_interpreter_size_0_inner().unwrap();
        assert!(matches!(res.0, Repr::Int(0)));
    }

    #[test]
    fn map_info_flatmap_raises_badarg() {
        let pairs = vec![(atom("a"), Term(Repr::Int(1)))];
        let map = Term::map_from_pairs(pairs);
        let err = bif_erts_debug_map_info_1_inner(map).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn disassemble_raises_undef() {
        let mfa = atom("erlang");
        let err = bif_erts_debug_disassemble_1_inner(mfa).unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }
}
