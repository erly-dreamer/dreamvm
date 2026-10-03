//! Regression: a fun call in tail position must be a real tail call -- the
//! `call_fun | deallocate | return` triple is fused into the C BEAM
//! `i_call_fun_last` (dreamvm-ir `fuse_call_fun_last`), so it grows no stack
//! frame and leaves no caller frame in the live stacktrace.
//!
//! ## The gap
//!
//! DREAM lowered `call_fun`/`call_fun2` to the non-tail `CallFun`/`CallFun2`
//! ops unconditionally. When such a call sat in tail position (the common
//! `call_fun | deallocate | return` shape the compiler emits for a polymorphic
//! fun call -- e.g. `gen:do_for_proc/2`'s `Fun(Pid)`), DREAM pushed a
//! `ReturnFrame` for the caller anyway. Two BEAM-compat divergences followed
//! vs C BEAM, which fuses the triple into `i_call_fun_last`:
//!
//! 1. **Stacktrace shape.** A process whose live stack runs *through* the tail
//!    fun call leaked the caller frame. `gen_server:call/2` to a named server
//!    showed a spurious `{gen,do_for_proc,2,_}` frame in the client stacktrace
//!    of every crash report / `process_info(_, current_stacktrace)`.
//! 2. **Space.** A tail-recursive loop dispatched through a polymorphic fun
//!    grew O(N) stack frames where C BEAM runs in O(1).
//!
//! ## What pins what
//!
//! `result/0` captures its own live stacktrace from `capture/0`, which is
//! reached *via* `drive/2`'s tail fun-call. With the fix the intermediate
//! `drive/2` frame is absent (the tail call left no frame) -> `clean`; the
//! pre-fix VM leaked it -> `leaked`. The fixture's `drive/2` ends in a literal
//! `call_fun | deallocate 1 | return` (confirmed via `beam_disasm`), kept
//! polymorphic by a second `drive/2` call site so the compiler does not
//! specialise it into a direct `call_last`.
//!
//! The fixture is committed pre-compiled against the `mise.toml`-pinned OTP
//! (29.0.5) and lives inside the interp test crate -- it is NOT a shared
//! `dreamvm-test-fixtures` entry and is untouched by `cargo xtask gen-fixtures`.
//!
//! OTP 29.0.5 oracle (verified live): `result()` -> `clean`.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::portable;

use dreamvm::Vm;
use erly_etf::Term;

const FIXTURE_BYTES: &[u8] = include_bytes!("fixtures/call_fun_last_stacktrace.beam");

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

/// A polymorphic fun call in tail position leaves no caller frame in the live
/// stacktrace (the `i_call_fun_last` fusion), matching the OTP 29.0.5 oracle.
#[test]
fn tail_fun_call_leaves_no_caller_frame() {
    let mut vm = Vm::new();
    vm.load_bytes(FIXTURE_BYTES)
        .expect("call_fun_last_stacktrace.beam must load");
    let got = vm
        .run_scheduled_etf("call_fun_last_stacktrace", "result", &[])
        .map(portable)
        .expect("result/0 must run to completion");
    assert_eq!(
        got,
        atom("clean"),
        "a fun call in tail position (`call_fun | deallocate | return`) must be \
         fused into i_call_fun_last and leave no `drive/2` caller frame in the \
         live stacktrace (OTP 29.0.5 oracle = clean); got `leaked` means the \
         non-tail CallFun pushed a stale ReturnFrame"
    );
}
