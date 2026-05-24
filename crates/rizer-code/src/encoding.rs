//! ETF encoding for `code:all_loaded/0`, `code:which/1`,
//! `code:module_status/0`, `code:module_status/1` (single and list forms),
//! `code:get_path/0`, `code:get_mode/0`, `code:purge/1`, and
//! `code:soft_purge/1` RPC envelopes.
//!
//! Nine entry points:
//! - [`encode_all_loaded_call`]: `code:all_loaded()` -- list all loaded
//!   modules with their source paths.
//! - [`encode_which_call`]: `code:which(Module)` -- find where a module's
//!   object code lives.
//! - [`encode_module_status_call`]: `code:module_status(Module)` -- check
//!   whether a loaded module matches its on-disk file.
//! - [`encode_module_status_list_call`]: `code:module_status(Modules)` --
//!   check the status of a list of modules in one call.
//! - [`encode_module_status_all_call`]: `code:module_status()` -- status
//!   of every loaded module in one call.
//! - [`encode_get_path_call`]: `code:get_path()` -- the current code path.
//! - [`encode_get_mode_call`]: `code:get_mode()` -- interactive or embedded.
//! - [`encode_purge_call`]: `code:purge(Module)` -- remove old code for
//!   a module. Destructive; kills processes still in old code.
//! - [`encode_soft_purge_call`]: `code:soft_purge(Module)` -- remove old
//!   code only if no processes are still using it. Destructive but safe;
//!   returns `BlockedByProcess` rather than killing processes.
//!
//! All nine return an [`RpcEnvelope`] ready to feed to `Rpc::call`.

use rizer_etf::Term;
use rizer_symbols::Atom;

pub use rizer_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `code:all_loaded()` envelope.
///
/// Returns a list of `{Module, Loaded}` tuples for all currently loaded
/// modules. `Loaded` is a `loaded_filename()`: an absolute path string,
/// or the atom `preloaded` or `cover_compiled`.
///
/// Reference: `lib/kernel/src/code.erl:794-797`.
pub fn encode_all_loaded_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("all_loaded"),
        args: Term::Nil,
        label: "code:all_loaded",
    }
}

/// Encode a `code:which(Module)` envelope.
///
/// Returns the location of the object code for `Module`. OTP returns:
/// - An absolute path string when the module is loaded from a file.
/// - The atom `preloaded` for preloaded modules.
/// - The atom `cover_compiled` for Cover-compiled modules.
/// - The atom `non_existing` when the module is not loaded and cannot be
///   found on the code path. The decoder surfaces this as `Ok(None)`.
///
/// Reference: `lib/kernel/src/code.erl:1779-1789`.
pub fn encode_which_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("which"),
        args: list1(Term::Atom(module.clone())),
        label: "code:which",
    }
}

/// Encode a `code:module_status(Module)` envelope.
///
/// Returns one of `not_loaded`, `loaded`, `modified`, or `removed`.
/// The decoder maps these to `ModuleStatus` variants.
///
/// Reference: `lib/kernel/src/code.erl:2083-2089`.
pub fn encode_module_status_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("module_status"),
        args: list1(Term::Atom(module.clone())),
        label: "code:module_status",
    }
}

/// Encode a `code:module_status(Modules)` (list form) envelope.
///
/// `Modules` is a list of module atoms. OTP's `module_status/1` list clause
/// dispatches on `is_list(Modules)` and returns `[{module(), module_status()}]`
/// -- one entry per module in the same order as the input list.
///
/// This is the same function name and arity as the single-module form
/// (`module_status(Module :: module())`); OTP distinguishes the two clauses
/// by guard: `is_list(Modules)` vs `is_atom(Module)`. Both are arity-1 on
/// the wire; use [`encode_module_status_call`] for the single-atom form.
///
/// Reference: `lib/kernel/src/code.erl:2085-2087`.
pub fn encode_module_status_list_call(modules: &[Atom]) -> RpcEnvelope {
    let module_list = if modules.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: modules.iter().map(|m| Term::Atom(m.clone())).collect(),
            tail: Box::new(Term::Nil),
        }
    };
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("module_status"),
        args: list1(module_list),
        label: "code:module_status/1[list]",
    }
}

/// Encode a `code:module_status()` (no-arg form) envelope.
///
/// Returns `[{Module, ModuleStatus}]` -- the status of every currently
/// loaded module. The `ModuleStatus` atoms are the same set that
/// `module_status/1` uses: `not_loaded`, `loaded`, `modified`, `removed`.
///
/// Reference: `lib/kernel/src/code.erl:2054-2057`.
pub fn encode_module_status_all_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("module_status"),
        args: Term::Nil,
        label: "code:module_status/0",
    }
}

/// Encode a `code:get_path()` envelope.
///
/// Returns the current code path as a list of directory strings
/// (`[file:filename()]`). Each entry is a charlist (list of codepoint
/// integers) over dist.
///
/// Reference: `lib/kernel/src/code.erl:1063-1065`.
pub fn encode_get_path_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("get_path"),
        args: Term::Nil,
        label: "code:get_path",
    }
}

/// Encode a `code:get_mode()` envelope.
///
/// Returns `interactive` or `embedded`. The decoder maps these to
/// `CodeMode` variants.
///
/// Reference: `lib/kernel/src/code.erl:1278-1279`.
pub fn encode_get_mode_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("get_mode"),
        args: Term::Nil,
        label: "code:get_mode",
    }
}

/// Encode a `code:purge(Module)` envelope.
///
/// **Destructive.** Removes old code for `Module`. Any process still
/// executing old code is killed. Returns `true` if any process needed to
/// be killed during the purge; `false` otherwise.
///
/// The decoder surfaces this as `PurgeResult { did_kill: bool }`; both
/// `true` and `false` are success -- the caller is told whether processes
/// running old code were terminated.
///
/// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
/// `lib/kernel/src/code_server.erl:1202-1204`.
pub fn encode_purge_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("purge"),
        args: list1(Term::Atom(module.clone())),
        label: "code:purge",
    }
}

/// Encode a `code:soft_purge(Module)` envelope.
///
/// **Destructive, but safe.** Removes old code for `Module` only if no
/// process is still executing it. Returns `true` when the purge succeeded
/// (`SoftPurgeResult::Purged`), or `false` when at least one process is
/// still using the old version (`SoftPurgeResult::BlockedByProcess`).
///
/// `BlockedByProcess` is NOT an error; it is a semantically distinct
/// success state that the caller must handle explicitly (retry, wait,
/// alert, etc.). The decoder surfaces this as `SoftPurgeResult` precisely
/// to prevent accidental coercion.
///
/// Reference: `lib/kernel/src/code.erl:738-740`.
pub fn encode_soft_purge_call(module: &Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("code"),
        function: known_atom("soft_purge"),
        args: list1(Term::Atom(module.clone())),
        label: "code:soft_purge",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

pub(crate) fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
