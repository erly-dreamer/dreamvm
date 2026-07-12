//! The `erlang:prepare_loading/2` handle registry.
//!
//! OTP's prepared-code handle is **a reference**:
//!
//! ```erlang
//! -opaque prepared_code() :: reference().
//! ```
//!
//! (`erts/preloaded/src/erlang.erl:394`), and OTP's own `erlang.erl` GUARDS on
//! that:
//!
//! ```erlang
//! load_module(Mod, Code) ->
//!     case erlang:prepare_loading(Mod, Code) of
//!         {error,_}=Error -> Error;
//!         Prep when erlang:is_reference(Prep) -> ...
//!     end.
//! ```
//!
//! (`erlang.erl:7513`). DREAM used to return a `{'$dream_prepared_code', Module,
//! Beam}` tuple instead, on the reasoning that a tuple round-trips through the
//! term heap. It does -- but it fails that `is_reference` guard, so
//! `erlang:load_module/2` (running OTP's REAL `erlang.erl` bytecode) raised
//! `case_clause` on DREAM where C BEAM returns `{module, Module}`. That is a
//! parity bug, and this registry is the fix: the handle is a genuine reference,
//! and the loader state it names lives here.
//!
//! The emulator holds OTP's loader state off the process heap too (an
//! `erts_alloc_loader_state` allocation the magic reference points at); this is
//! the same shape, in safe Rust.
//!
//! **Lifetime deviation (documented, not silent).** OTP frees an abandoned
//! loader state when its reference is garbage-collected. DREAM has no finalizer
//! on a plain reference, so an entry stashed by `prepare_loading` and never
//! passed to `finish_loading` retains its `.beam` bytes for the life of the VM.
//! Every in-tree consumer (the boot loader, `code_server`, `erlang:load_module`)
//! finishes what it prepares in the same call sequence, so nothing accumulates
//! in practice.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use erly_symbols::{Atom, Ref};

/// A prepared, validated module image awaiting `finish_loading/1`.
type Prepared = (Atom, Vec<u8>);

fn registry() -> &'static Mutex<HashMap<Ref, Prepared>> {
    static REGISTRY: OnceLock<Mutex<HashMap<Ref, Prepared>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Stash a validated image under a freshly minted `handle` (`prepare_loading`).
pub fn stash(handle: Ref, module: Atom, beam: Vec<u8>) {
    registry()
        .lock()
        .expect("prepared-code registry is not poisoned")
        .insert(handle, (module, beam));
}

/// Read a stashed image WITHOUT consuming it
/// (`has_prepared_code_on_load/1`, which OTP calls before `finish_loading/1`).
pub fn peek(handle: &Ref) -> Option<Prepared> {
    registry()
        .lock()
        .expect("prepared-code registry is not poisoned")
        .get(handle)
        .cloned()
}

/// CONSUME a stashed image (`finish_loading/1`): the loader state is spent by
/// the load, exactly as OTP's is.
pub fn take(handle: &Ref) -> Option<Prepared> {
    registry()
        .lock()
        .expect("prepared-code registry is not poisoned")
        .remove(handle)
}
