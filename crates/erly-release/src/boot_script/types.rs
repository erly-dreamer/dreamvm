//! Public types for the `.boot` file view.
//!
//! All structs are `Send + Sync + 'static`. No borrows into the source
//! `Term`; every value is owned.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level
// ---------------------------------------------------------------------------

/// A parsed OTP `.boot` file.
///
/// Corresponds to the `{script, {Name, Vsn}, Instructions}` 3-tuple
/// that `systools_make:generate_script/4` emits via `term_to_binary/1`
/// and `init.erl::eval_script/2` interprets at boot time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootScript {
    /// Release name (the `Name` slot of the `{Name, Vsn}` identifier).
    /// For OTP bootstrap scripts this is `"Erlang/OTP"`.
    pub name: String,
    /// Release version string (the `Vsn` slot).
    pub vsn: String,
    /// Boot instructions in source order.
    ///
    /// Order is semantically significant: a module cannot be applied
    /// before it is `primLoad`ed. The reader preserves source order;
    /// callers must not reorder without understanding the dependency.
    pub instructions: Vec<Instruction>,
}

// ---------------------------------------------------------------------------
// Instruction
// ---------------------------------------------------------------------------

/// A single boot-script instruction.
///
/// The set is closed: `init.erl::eval_script/2` pattern-matches exactly
/// these seven tags and fires `unexpected command in bootfile` for anything
/// else. This enum mirrors that closed set. If OTP adds a tag in a future
/// release, the enum gains a variant deliberately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    /// `{preLoaded, [Modules]}`: modules already loaded into the runtime
    /// by ERTS before any boot-script instruction runs. `init.erl::
    /// eval_script/2` skips the instruction without reading the module
    /// list, so the payload is informational metadata this reader
    /// preserves; which-modules-are-preloaded queries are answered by
    /// `code_server`'s own registry, not from this instruction.
    PreLoaded(Vec<Atom>),

    /// `{progress, Info}`: a milestone marker.
    ///
    /// `Info` is an arbitrary term carried as-is; in practice OTP only
    /// writes atoms (`preloaded`, `kernel_load_completed`,
    /// `modules_loaded`, `init_kernel_started`, `started`, ...) but the
    /// grammar imposes no restriction. `init:get_status/0` types
    /// `ProvidedStatus` as `term()`; `init` records the value so
    /// `init:get_status/0` can surface boot progress.
    Progress(Term),

    /// `{path, [Paths]}`: replaces the code-search path.
    ///
    /// Each entry is a string (often containing `$ROOT` or `$<Var>`
    /// substitution placeholders). `init` resolves the entries and calls
    /// `erl_prim_loader:set_path/1` with the result: the loader path is
    /// replaced, not appended. If the runtime was started with a `-path`
    /// command-line flag, `init` ignores the instruction entirely
    /// (`init.erl::eval_script/2`).
    Path(Vec<String>),

    /// `{primLoad, [Modules]}`: modules to load via the primitive loader.
    ///
    /// `init` starts with primitive loading enabled, so every `primLoad`
    /// before `{kernel_load_completed}` loads eagerly regardless of mode.
    /// At `{kernel_load_completed}` the boot's load mode settles: embedded
    /// mode keeps eager loading, interactive mode defers the remaining
    /// entries to the code server (`init.erl::eval_script/2`). Order
    /// within the list is preserved.
    PrimLoad(Vec<Atom>),

    /// `{kernel_load_completed}`: a one-element tag tuple (no payload
    /// fields) marking the transition from kernel-load to user-load phase.
    ///
    /// `init` switches primitive loading on or off according to the boot
    /// mode at this point (`prim_load = mode == embedded`).
    KernelLoadCompleted,

    /// `{kernelProcess, Server, {Mod, Fun, Args}}`: a process for `init`
    /// to start and supervise during boot.
    ///
    /// `init` links the returned pid and records `{Server, Pid}` in its
    /// internal kernel list (`init.erl::new_kernelpid/3`); it does not
    /// register the name with `whereis/1`.
    KernelProcess {
        /// The kernel-process name `init` records for the started process.
        server: Atom,
        /// The MFA to call to start the process.
        mfa: ApplyMfa,
    },

    /// `{apply, {Mod, Fun, Args}}`: an arbitrary MFA to apply during boot.
    ///
    /// Used by `systools` to bootstrap application startup
    /// (`application:start_boot/2` for each application in the release).
    Apply(ApplyMfa),
}

// ---------------------------------------------------------------------------
// ApplyMfa
// ---------------------------------------------------------------------------

/// A module-function-arguments triple carried by boot-script instructions.
///
/// Distinct from the identity `erly_symbols::Mfa`: this carries literal
/// apply/3 argument terms rather than an arity integer.
///
/// `args` is `Vec<Term>` because `apply/3` semantics make the arguments
/// arbitrary terms; the boot-script reader does not interpret them.
/// Callers that want typed MFA payloads layer their own projection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyMfa {
    /// The module atom.
    pub module: Atom,
    /// The function atom.
    pub function: Atom,
    /// Arguments as opaque `Term`s.
    pub args: Vec<Term>,
}
