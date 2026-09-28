//! `erts_debug:*` BIFs: debug and inspection surface.
//!
//! # Coverage
//!
//! OTP exports 20 BIFs from `erts_debug` (plus 6 Erlang-implemented helpers).
//! DREAM implements the ones with real production callers here; the rest are
//! `error:undef` stubs so callers that catch errors degrade gracefully.
//! The selected build currently implements `same/2` at the lexical resident
//! boundary. The other raw owning-term BIF bodies remain inverse-only.
//!
//! # Sizing approximation
//!
//! DREAM's in-memory representation does not match BEAM's `Eterm` word layout,
//! so the exact word counts diverge. The BEAM-compatible contract is "a finite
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

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

/// Compare exact resident word identity, as OTP's `BIF_ARG_1 == BIF_ARG_2`.
///
/// Both values remain borrowed under one process owner. Equal but separately
/// allocated compounds return false, while aliases and equal immediates
/// return true (`beam_debug.c::erts_debug_same_2`).
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erts_debug", name = "same", arity = 2, cost = 1)]
pub fn bif_erts_debug_same_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let same = match args.with_term_ref_pair(0, 1, |left, right| left.same_tagged_word(right)) {
        Ok(Ok(same)) => same,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected word comparison leaves an exception terminal");
        }
    };
    call.return_atom(args, Atom::known(if same { "true" } else { "false" }))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected boolean return leaves an exception terminal")
        })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[rustfmt::skip]
mod legacy {
use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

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
// Sizing
// ---------------------------------------------------------------------------
//
// Two walks live in `dreamvm-term`, which is the canonical home:
// `Term::heap_word_size` counts every OCCURRENCE (OTP's `size_object`, and the
// same walk the scheduler's `max_heap_size` mailbox fold uses), and
// `Term::shared_heap_word_size` counts every distinct NODE once (OTP's
// `size_shared`). They are not interchangeable -- terms really do share
// subtrees, both from ordinary Erlang like `X = f(), {X, X}` and from DREAM's
// sharing-preserving copy -- and the three OTP entry points split across them:
// `flat_size/1` is the flat walk, `size_shared/1` the shared one, and `size/1`
// is not a BIF at all.

// ---------------------------------------------------------------------------
// flat_size/1, size/1
// ---------------------------------------------------------------------------

/// `erts_debug:flat_size/1(Term)` -- size in heap words as if not shared.
///
/// Exact for every term shape EXCEPT large maps (>32 keys = HAMT in C BEAM).
/// A HAMT's heap size depends on its trie shape, which OTP sets via
/// `erts_internal_hash` of each key -- and for immediate keys (atoms/pids/ports/
/// refs) that hashes the raw tagged Eterm, i.e. a runtime atom-table index that
/// differs between VMs. So atom-keyed large-map flat_size is FUNDAMENTALLY
/// non-reproducible vs OTP (the dominant >32 case: Elixir structs, config, JSON).
/// DREAM returns a faithful flatmap-shaped lower-bound for large maps -- a
/// documented BEAM-compat limitation, not a bug (see backlog). Small maps (<=32,
/// flatmap) and all non-map terms are exact.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_flat_size_1`.
#[bif(module = "erts_debug", name = "flat_size", arity = 1, cost = 1)]
pub fn bif_erts_debug_flat_size_1(term: Term) -> Result<Term, Exception> {
    Ok(Term::int(term.heap_word_size() as i64))
}

// There is deliberately no native `erts_debug:size/1`.
//
// It is NOT a BIF in OTP -- `bif.tab` carries `flat_size/1` and
// `size_shared/1` but not `size/1`, which is ordinary Erlang in
// `lib/kernel/src/erts_debug.erl`: a recursive walk over a `gb_trees` "seen"
// set whose membership test is `erts_debug:same/2`. DREAM loads that module
// and implements `same/2` faithfully, so the real implementation works as
// written.
//
// A native one used to shadow it and answered the FLAT size, which made
// `erts_debug:size/1` disagree with OTP on any term containing sharing --
// 3 145 725 against OTP's 60 for a 20-deep shared DAG. Overriding an
// Erlang-implemented stdlib function with a native approximation is how that
// happened; the fix was to stop.

// ---------------------------------------------------------------------------
// same/2
// ---------------------------------------------------------------------------

/// `erts_debug:same/2(A, B)` -- physical (pointer) identity in BEAM.
///
/// Like OTP, DREAM compares the arguments' exact tagged words. Equal immediate
/// values therefore return `true`; heap-backed terms return `true` only when
/// both arguments refer to the same cell. The borrowed arguments are
/// intentional: cloning before this comparison would erase the distinction
/// between argument identity and BIF-local ownership.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_same_2`
/// (`BIF_ARG_1 == BIF_ARG_2` -- raw Eterm word comparison).
#[bif(module = "erts_debug", name = "same", arity = 2, cost = 1)]
pub fn bif_erts_debug_same_2(a: &Term, b: &Term) -> Result<Term, Exception> {
    Ok(if a.has_same_tagged_word(b) {
        atom_true()
    } else {
        atom_false()
    })
}

// ---------------------------------------------------------------------------
// unaligned_bitstring/2
// ---------------------------------------------------------------------------

/// `erts_debug:unaligned_bitstring(Bitstring, Offset)` -- the same bits, stored
/// at a non-zero bit offset.
///
/// The result is *equal* to the input; only its internal alignment differs.
/// That is the whole point: OTP's own suites use it to drive every binary
/// operation down its unaligned path, through the helper they spell
/// `make_unaligned(Bin) -> erts_debug:unaligned_bitstring(Bin, 3)`. Without
/// it those suites raise `undef` and take their entire case with them --
/// `binary_module_SUITE`'s `copy`, `random_ref_comp` and `random_ref_fla_comp`
/// (which compare against the `binref` reference implementation), and
/// `num_bif_SUITE`'s `bin_to_int`, among others.
///
/// `Offset` must be a small integer with `0 < Offset < 8`; anything else,
/// including a non-bitstring first argument, is `badarg`. OTP's C
/// implementation allocates a fresh off-heap binary large enough for
/// `Offset + bit_size(Bitstring)` and returns a sub-binary over it starting at
/// `Offset`; DREAM's bitstring term carries a bit offset natively, so the same
/// shape is expressible directly.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_unaligned_bitstring_2`.
#[bif(
    module = "erts_debug",
    name = "unaligned_bitstring",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_debug_unaligned_bitstring_2(
    bitstring: Term,
    offset: Term,
) -> Result<Term, Exception> {
    let ReprView::Int(raw_offset) = offset.view() else {
        return Err(Exception::badarg_no_interner());
    };
    // OTP: `if (!(0 < offset && offset < 8)) BIF_ERROR(BIF_P, BADARG);`
    if !(0 < raw_offset && raw_offset < 8) {
        return Err(Exception::badarg_no_interner());
    }
    let offset = raw_offset as u64;

    // Source bits, MSB-first from bit 0, whatever the input's own alignment.
    let (source, bit_len) = match bitstring.view() {
        ReprView::Binary(bytes) => (bytes.to_vec(), (bytes.len() as u64) * 8),
        ReprView::BitBinary(bb) => {
            let (canon, _tail) = bb.to_canonical_bytes();
            (canon, bb.bit_len())
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let mut out = vec![0u8; (offset + bit_len).div_ceil(8) as usize];
    for index in 0..bit_len {
        let bit = (source[(index / 8) as usize] >> (7 - (index % 8))) & 1;
        let target = offset + index;
        out[(target / 8) as usize] |= bit << (7 - (target % 8));
    }
    Ok(Term::bitstring(out.into(), offset, bit_len))
}

// ---------------------------------------------------------------------------
// size_shared/1, copy_shared/2
// ---------------------------------------------------------------------------

/// `erts_debug:size_shared/1(Term)` -- size counting each distinct node once.
///
/// A term reachable by several paths contributes once, so a shared graph
/// reports its real size instead of the size of its unfolded tree. Verified
/// against OTP 29.0.5 on `mk(N) -> X = mk(N-1), {X, X}`: at depth 20 both
/// engines answer 60, where `flat_size/1` answers 3 145 725.
///
/// One documented difference remains, and it is not this walk's: OTP skips
/// anything in a literal pool (`erts_is_literal` in `size_shared`), so a
/// compile-time constant like `{a, b}` answers 0 there and 3 here. DREAM does
/// not pool module literals at all -- its own register row -- so there is
/// nothing to recognise yet; when literal pooling lands this needs the same
/// exclusion.
///
/// OTP source: `erts/emulator/beam/copy.c::size_shared`.
#[bif(module = "erts_debug", name = "size_shared", arity = 1, cost = 1)]
pub fn bif_erts_debug_size_shared_1(term: Term) -> Result<Term, Exception> {
    Ok(Term::int(term.shared_heap_word_size() as i64))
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
/// OTP gates this BIF: with `available_internal_state` unset every key raises
/// `error:undef`; once set, a key OTP does not know raises `error:badarg`.
/// DREAM has no gate -- its internal state is permanently available, which is
/// what the `available_internal_state` key itself reports -- so DREAM gives
/// the answers OTP gives in the *enabled* state:
///
/// - `available_internal_state` -> `true` (always available; no gate needed)
/// - `reds_left` -> `0` (no reduction counter in the current call context)
/// - `memory` -> `[]` (allocator memory stats; DREAM uses Rust alloc)
/// - Any other key -> raises `error:badarg`
///
/// `badarg` rather than `undef` is load-bearing, not cosmetic. OTP's own test
/// suites treat `undef` as "the gate is shut" and respond by enabling the gate
/// and *calling again* -- `ets_SUITE`'s `pid_status/1` and
/// `wait_for_memory_deallocations/0` both do. A VM that answers `undef` to a
/// key it will never know turns that idiom into an infinite retry loop, which
/// is what used to hang `ets_SUITE` on its first case. `badarg` is the answer
/// those callers read as "this emulator does not have that internal state",
/// and they degrade instead of looping.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::erts_debug_get_internal_state_1`
/// (the `available_internal_state` gate at its head, `BIF_ERROR(BIF_P, BADARG)`
/// at its tail).
#[bif(
    module = "erts_debug",
    name = "get_internal_state",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_debug_get_internal_state_1(key: Term) -> Result<Term, Exception> {
    match key.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "available_internal_state" => Ok(atom_true()),
            "reds_left" => {
                // Reduction counter not accessible here; 0 is honest.
                Ok(Term::int(0))
            }
            "memory" => {
                // DREAM uses the Rust global allocator; no per-allocator stats.
                Ok(Term::nil())
            }
            _ => Err(Exception::badarg_no_interner()),
        },
        // OTP dispatches on tuple keys too and falls through to the same
        // `BADARG` tail for anything it does not recognise.
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erts_debug:set_internal_state/2(Key, Value)` -- configure BEAM-internal
/// state.
///
/// In OTP, `{available_internal_state, true}` enables other `get/set`
/// probes. DREAM has no internal-state gate; the flag is accepted silently.
/// The previous value `false` is returned for the `available_internal_state`
/// key (matching OTP first-call semantics).
///
/// `ets_force_trap` answers `notsup`. In OTP the knob exists only when the
/// emulator was built with `ETS_DBG_FORCE_TRAP`; a released C BEAM is not, and
/// returns `notsup` so the caller proceeds without it. DREAM has no
/// force-trap mode either, so `notsup` is both the truthful answer and the
/// same branch a released C BEAM puts the caller on. It matters because
/// `ets_SUITE`'s `init_per_suite/1` and `end_per_suite/1` call it uncaught:
/// an `undef` there fails the config function and auto-skips the whole suite.
///
/// All other keys raise `error:badarg` -- these are scheduler/GC knobs that
/// have no DREAM analogue, and `badarg` is what OTP answers for a key it does
/// not recognise once the gate is open. See
/// [`bif_erts_debug_get_internal_state_1`] for why answering `undef` instead
/// hangs the callers that guard with try/catch: they read `undef` as "enable
/// the gate and retry", and retry forever.
///
/// `wait` is one of those keys. OTP blocks until the named aux work (thread
/// progress, deallocations, timer cancellations) has completed; DREAM has no
/// deferred-deallocation or thread-progress machinery to wait on, and
/// answering `ok` would promise a barrier that does not exist. `badarg` is the
/// answer `ets_SUITE`'s `wait_for_memory_deallocations/0` documents as "the
/// emulator we run on does not have the wait internal state", and it falls
/// back to a sleep.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::erts_debug_set_internal_state_2`
/// (the `available_internal_state` arm, then the gate, then
/// `BIF_ERROR(BIF_P, BADARG)` at its tail).
#[bif(
    module = "erts_debug",
    name = "set_internal_state",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_debug_set_internal_state_2(key: Term, _value: Term) -> Result<Term, Exception> {
    match key.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "available_internal_state" => {
                // Pretend state transitions: first call -> was false.
                Ok(atom_false())
            }
            // Compiled out of a released C BEAM, and absent from DREAM.
            "ets_force_trap" => Ok(atom_str(b"notsup")),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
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
    Ok(Term::nil())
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
    Ok(Term::int(0))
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
    match map.view() {
        ReprView::HamtMap(hm) => {
            let size = hm.len() as i64;
            let key = atom_str(b"size");
            let val = Term::int(size);
            let pair = Term::tuple(vec![key, val]);
            Ok(Term::cons(pair, Term::nil()))
        }
        ReprView::Map(_) => {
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
/// In OTP this reroutes **all calls** to the matched MFA to
/// `error_handler:breakpoint/3`, returning the count of functions affected
/// (`lib/kernel/src/erts_debug.erl:50`). This is the sole mechanism the `int`
/// debugger uses to make a module "interpreted": `int:i/1` reloads the module
/// then asserts `true = erts_debug:breakpoint({Mod,'_','_'},true) > 0`
/// (`lib/debugger/src/int.erl:891`). A rerouted call lands in
/// `error_handler:breakpoint(M,F,A) -> int:eval/3 -> dbg_debugged:eval/3 ->
/// dbg_ieval:eval/3`, the pure-Erlang meta-interpreter. The meta-interpreter
/// is pure Erlang but is *only reached* via this reroute -- there is no
/// "meta-interpreter-only" path that bypasses the breakpoint mechanism.
///
/// # DREAM implementation
///
/// The real reroute lives in the interpreter's call-dispatch choke-point, not
/// here: `erts_debug:breakpoint/2` needs the loaded module's function list to
/// count matches, which only the interp's module table exposes, so it is
/// handled as a dispatch **intercept**
/// (`dreamvm_interp::Interp::try_intercept_erts_debug_breakpoint`). That
/// intercept populates [`crate::breakpoint`] (the module-keyed reroute
/// registry) and returns the match count. A separate dispatch hook
/// (`try_reroute_breakpoint`, gated on
/// [`crate::breakpoint::any_breakpoint_active`]) redirects every call into an
/// interpreted module to `error_handler:breakpoint(Mod, Func, Args)` -> the
/// pure-Erlang meta-interpreter, mirroring the C BEAM. The meta-interpreter
/// reads the module's abstract code from `dbg_iserver` and never re-enters the
/// native bytecode, so the reroute does not loop.
///
/// This `#[bif]` body remains only as the canonical-BIF-table entry (for
/// `is_builtin/3` + IR-lowering bookkeeping); the intercept fires before the
/// BIF table is consulted, so this body is unreachable on the normal dispatch
/// path. It keeps the honest `undef` for the degenerate no-module-table path
/// (a recursive dispatch loop with no `proc_ctx`), where the intercept cannot
/// count matches.
///
/// OTP source: `erts/emulator/beam/beam_debug.c::erts_debug_breakpoint_2`,
/// `lib/kernel/src/erts_debug.erl:50-66`.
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_atom_table::AtomTable;

    use super::*;

    fn atom(s: &str) -> Term {
        let tmp = AtomTable::default();
        Term::atom_indexed(tmp.intern(s).expect("test atom"))
    }

    // These mirror OTP 29 `erts_debug:flat_size/1` exactly (verified against
    // `mise exec erlang -- escript`). Immediates are 0 heap words.

    #[test]
    fn flat_size_small_int_is_zero_words() {
        // OTP: a small int is an immediate, 0 heap words.
        let res = bif_erts_debug_flat_size_1_inner(Term::int(42)).unwrap();
        assert!(matches!(res.view(), ReprView::Int(0)));
    }

    #[test]
    fn flat_size_nil_is_zero_words() {
        // OTP: nil is an immediate, 0 heap words.
        let res = bif_erts_debug_flat_size_1_inner(Term::nil()).unwrap();
        assert!(matches!(res.view(), ReprView::Int(0)));
    }

    #[test]
    fn flat_size_tuple_of_two_ints_is_three() {
        // OTP: arity(2) + 1 header word = 3; the int elements are immediate (0).
        let t = Term::tuple(vec![Term::int(1), Term::int(2)]);
        let res = bif_erts_debug_flat_size_1_inner(t).unwrap();
        assert!(matches!(res.view(), ReprView::Int(3)));
    }

    #[test]
    fn flat_size_proper_list_of_three_is_six() {
        // OTP: [1,2,3] = 3 cons cells * 2 words = 6 (the ints are immediate).
        let l = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        let res = bif_erts_debug_flat_size_1_inner(l).unwrap();
        assert!(matches!(res.view(), ReprView::Int(6)));
    }

    #[test]
    fn flat_size_empty_tuple_is_zero() {
        // OTP: the empty tuple is a global literal, 0 words.
        let res = bif_erts_debug_flat_size_1_inner(Term::tuple(vec![])).unwrap();
        assert!(matches!(res.view(), ReprView::Int(0)));
    }

    #[test]
    fn flat_size_float_is_two() {
        // OTP: boxed header + one 64-bit data word.
        let res = bif_erts_debug_flat_size_1_inner(Term::float(1.5)).unwrap();
        assert!(matches!(res.view(), ReprView::Int(2)));
    }

    #[test]
    fn flat_size_small_binary_is_heap_bits() {
        // OTP: <<1,2,3>> = heap bits, 2 + ceil(3/8) = 3.
        let res = bif_erts_debug_flat_size_1_inner(Term::binary(vec![1, 2, 3])).unwrap();
        assert!(matches!(res.view(), ReprView::Int(3)));
    }

    #[test]
    fn flat_size_large_binary_is_refc() {
        // OTP: a binary over 64 bytes is refc, fixed 8 words (BinRef + SubBits).
        let res = bif_erts_debug_flat_size_1_inner(Term::binary(vec![0u8; 100])).unwrap();
        assert!(matches!(res.view(), ReprView::Int(8)));
    }

    #[test]
    fn same_equal_atoms_are_same() {
        let a = atom("hello");
        let b = atom("hello");
        let res = bif_erts_debug_same_2_inner(&a, &b).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true atom, got {res:?}"
        );
    }

    #[test]
    fn same_different_atoms_are_not_same() {
        let a = atom("hello");
        let b = atom("world");
        let res = bif_erts_debug_same_2_inner(&a, &b).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false atom, got {res:?}"
        );
    }

    #[test]
    fn same_equal_ints_are_same() {
        let a = Term::int(42);
        let b = Term::int(42);
        let res = bif_erts_debug_same_2_inner(&a, &b).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true atom, got {res:?}"
        );
    }

    #[test]
    fn same_distinguishes_equal_compound_cells() {
        let a = Term::tuple(vec![Term::int(1), Term::int(2)]);
        let b = Term::tuple(vec![Term::int(1), Term::int(2)]);
        assert_eq!(a, b);

        let res = bif_erts_debug_same_2_inner(&a, &b).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false atom, got {res:?}"
        );
    }

    #[test]
    fn same_recognizes_one_compound_cell() {
        let term = Term::tuple(vec![Term::int(1), Term::int(2)]);
        let res = bif_erts_debug_same_2_inner(&term, &term).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true atom, got {res:?}"
        );
    }

    #[test]
    fn size_shared_matches_flat_size_for_an_unshared_term() {
        let plain = Term::tuple(vec![Term::int(1), Term::int(2)]);
        assert_eq!(
            bif_erts_debug_flat_size_1_inner(plain.clone()).unwrap(),
            bif_erts_debug_size_shared_1_inner(plain).unwrap(),
            "a term with no sharing sizes identically either way"
        );
    }

    /// `flat_size/1` counts occurrences while `size_shared/1` counts nodes.
    ///
    /// The unsafe-arena representation preserves compound identity across a
    /// clone, so this construction contains one inner tuple reachable by two
    /// paths, as in the corresponding OTP term graph.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn size_shared_counts_a_shared_subterm_once() {
        // `X = {1, 2}, {X, X}` has one inner tuple reachable twice.
        let inner = Term::tuple(vec![Term::int(1), Term::int(2)]);
        let outer = Term::tuple(vec![inner.clone(), inner]);
        let flat = bif_erts_debug_flat_size_1_inner(outer.clone()).unwrap();
        let shared = bif_erts_debug_size_shared_1_inner(outer).unwrap();
        let (ReprView::Int(flat), ReprView::Int(shared)) = (flat.view(), shared.view()) else {
            panic!("both sizes must be integers");
        };
        assert_eq!(flat, 9, "outer 3 + inner 3 counted twice");
        assert_eq!(shared, 6, "outer 3 + inner 3 counted once");
    }

    #[test]
    fn copy_shared_returns_term_unchanged() {
        let t = Term::tuple(vec![Term::int(99)]);
        let flag = atom("false");
        let res = bif_erts_debug_copy_shared_2_inner(t.clone(), flag).unwrap();
        assert_eq!(res, t);
    }

    #[test]
    fn get_internal_state_available_internal_state() {
        let key = atom("available_internal_state");
        let res = bif_erts_debug_get_internal_state_1_inner(key).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "expected true, got {res:?}"
        );
    }

    #[test]
    fn get_internal_state_reds_left() {
        let key = atom("reds_left");
        let res = bif_erts_debug_get_internal_state_1_inner(key).unwrap();
        assert!(matches!(res.view(), ReprView::Int(0)));
    }

    /// `badarg`, not `undef`. OTP answers `undef` only while the
    /// `available_internal_state` gate is shut, and its own suites read that
    /// as "open the gate and call again"; a permanently-available VM that
    /// answers `undef` to a key it will never know sends them into an infinite
    /// retry.
    #[test]
    fn get_internal_state_unknown_key_raises_badarg() {
        for key in [atom("totally_made_up_key"), atom("flxctr_memory_usage")] {
            let err = bif_erts_debug_get_internal_state_1_inner(key).unwrap_err();
            assert_eq!(err.class, dreamvm_error::Class::Error);
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "expected badarg, got {:?}",
                err.value
            );
        }
    }

    /// The same contract on the setter, and specifically for `wait`, the key
    /// `ets_SUITE:wait_for_memory_deallocations/0` retries on `undef`.
    #[test]
    fn set_internal_state_unknown_key_raises_badarg() {
        for key in [atom("wait"), atom("totally_made_up_key")] {
            let err = bif_erts_debug_set_internal_state_2_inner(key, atom("thread_progress"))
                .unwrap_err();
            assert_eq!(err.class, dreamvm_error::Class::Error);
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "expected badarg, got {:?}",
                err.value
            );
        }
    }

    #[test]
    fn set_internal_state_available_internal_state_returns_false() {
        let key = atom("available_internal_state");
        let val = atom("true");
        let res = bif_erts_debug_set_internal_state_2_inner(key, val).unwrap();
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "expected false, got {res:?}"
        );
    }

    /// A released C BEAM has no `ETS_DBG_FORCE_TRAP` build and answers
    /// `notsup`; DREAM has no such mode either. `undef` would be a different
    /// claim, and `ok` would be a lie -- `ets_SUITE` reads the answer to
    /// decide whether to assert on trap behaviour.
    #[test]
    fn set_internal_state_ets_force_trap_is_notsup() {
        for value in ["true", "false"] {
            let res =
                bif_erts_debug_set_internal_state_2_inner(atom("ets_force_trap"), atom(value))
                    .unwrap();
            assert!(
                matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "notsup"),
                "expected notsup for {value}, got {res:?}"
            );
        }
    }

    #[test]
    fn instructions_returns_nil() {
        let res = bif_erts_debug_instructions_0_inner().unwrap();
        assert!(matches!(res.view(), ReprView::Nil));
    }

    #[test]
    fn interpreter_size_returns_zero() {
        let res = bif_erts_debug_interpreter_size_0_inner().unwrap();
        assert!(matches!(res.view(), ReprView::Int(0)));
    }

    #[test]
    fn map_info_flatmap_raises_badarg() {
        let pairs = vec![(atom("a"), Term::int(1))];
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
}
