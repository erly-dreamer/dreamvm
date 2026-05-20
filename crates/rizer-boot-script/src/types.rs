//! Public types for the `.boot` file view.
//!
//! All structs are `Send + Sync + 'static`. No borrows into the source
//! `Term`; every value is owned.

use rizer_etf::Term;
use rizer_symbols::Atom;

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
    /// `{preLoaded, [Modules]}` -- modules already loaded into the
    /// runtime by ERTS before any boot-script instruction runs.
    /// Informational at this point in `eval_script`; reserved so `init`
    /// can answer `code:all_loaded/0`-style queries.
    PreLoaded(Vec<Atom>),

    /// `{progress, Info}` -- a milestone marker.
    ///
    /// `Info` is an arbitrary term carried as-is; in practice OTP only
    /// writes atoms (`preloaded`, `kernel_load_completed`,
    /// `modules_loaded`, `init_kernel_started`, `started`, ...) but the
    /// grammar imposes no restriction -- `init:get_status/0` types
    /// `ProvidedStatus` as `term()`.  `init` records the value so
    /// `init:get_status/0` can surface boot progress.
    Progress(Term),

    /// `{path, [Paths]}` -- additions to the code-search path.
    ///
    /// Each entry is a string (often containing `$ROOT` or `$<Var>`
    /// substitution placeholders). `init` may ignore the instruction
    /// entirely if the runtime was started with a `-path` command-line
    /// flag.
    Path(Vec<String>),

    /// `{primLoad, [Modules]}` -- modules to load via the primitive loader.
    ///
    /// In embedded mode `init` loads them eagerly; in interactive mode
    /// loading is deferred to the code server. Order within the list is
    /// preserved.
    PrimLoad(Vec<Atom>),

    /// `{kernel_load_completed}` -- 0-element tag tuple marking the
    /// transition from kernel-load to user-load phase.
    ///
    /// `init` switches `prim_load` mode based on the embedded flag at
    /// this point.
    KernelLoadCompleted,

    /// `{kernelProcess, Server, {Mod, Fun, Args}}` -- a kernel process
    /// to start in the kernel supervision tree.
    ///
    /// `init` monitors and registers it under `Server`.
    KernelProcess {
        /// The name under which `init` registers the process.
        server: Atom,
        /// The MFA to call to start the process.
        mfa: ApplyMfa,
    },

    /// `{apply, {Mod, Fun, Args}}` -- arbitrary MFA to apply during boot.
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
/// Distinct from the identity `rizer_symbols::Mfa` -- this carries literal
/// apply/3 argument terms rather than an arity integer.
///
/// `args` is `Vec<Term>` because `apply/3` semantics make the arguments
/// arbitrary terms; the boot-script reader does not interpret them.
/// Consumers that want typed MFA payloads layer their own projection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyMfa {
    /// The module atom.
    pub module: Atom,
    /// The function atom.
    pub function: Atom,
    /// Arguments as opaque `Term`s.
    pub args: Vec<Term>,
}
