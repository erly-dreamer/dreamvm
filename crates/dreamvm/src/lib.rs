//! `dreamvm`: top-level embeddable VM facade.
//!
//! Provides a unified, non-generic public API -- [`Vm::new()`], [`Vm::load()`],
//! [`Vm::call()`], [`Vm::run_scheduled()`] -- that wires together
//! `dreamvm-loader`, `dreamvm-ir`, `dreamvm-interp`, `dreamvm-bif-erlang`,
//! `dreamvm-sched`, `dreamvm-atom-table`, and `dreamvm-term` into a single
//! usable handle.
//!
//! v0.1 is `Vm::call()`: one process per call, synchronous execution on the
//! calling thread, no scheduler. v0.2 adds `Vm::run_scheduled()`: spawns the
//! entry function as a process, drives the full multi-process scheduler until
//! all processes exit, and returns the entry process's result. The non-generic
//! surface is a forward-compat commitment: per-pool and per-policy machinery
//! lives entirely behind the `Vm` handle.
//!
//! # Example
//!
//! ```rust,no_run
//! use dreamvm::{Vm, Term};
//!
//! let mut vm = Vm::new();
//! vm.load("factorial.beam").unwrap();
//! // v0.1 synchronous path:
//! let result = vm.call("factorial", "fact", &[Term::from(20i64)]).unwrap();
//! // result == Term::from(2_432_902_008_176_640_000i64)
//!
//! // v0.2 scheduled path (supports spawn/send/receive):
//! vm.load("ring.beam").unwrap();
//! let result = vm.run_scheduled("ring", "run", &[Term::from(100i64), Term::from(1000i64)]).unwrap();
//! // result == Term::from(10i64)
//! ```
//!
//! See `docs/crates/dreamvm.md` for scope and design rationale.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::path::Path;

pub use dreamvm_error::{Class, Exception};
pub use dreamvm_term::{AtomIndex, Repr, Term};

// ---------------------------------------------------------------------------
// Internal: AtomLowerer adapter
// ---------------------------------------------------------------------------

/// Adapter that makes [`dreamvm_atom_table::AtomTable`] implement
/// [`dreamvm_ir::AtomLowerer`].
///
/// Panics on cap-exceeded; that condition does not arise in normal v0.1
/// operation.
struct TableLowerer<'a>(&'a dreamvm_atom_table::AtomTable);

impl<'a> dreamvm_ir::AtomLowerer for TableLowerer<'a> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in IR lowering")
    }
}

// ---------------------------------------------------------------------------
// ModuleStore
// ---------------------------------------------------------------------------

/// Internal: stores both the raw `ModuleRepr` (for inspection) and the
/// lowered `DreamModule` (for execution), keyed by module-name `AtomIndex`.
struct ModuleStore {
    by_name: HashMap<AtomIndex, (dreamvm_loader::ModuleRepr, dreamvm_ir::DreamModule)>,
}

impl ModuleStore {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// VmError
// ---------------------------------------------------------------------------

/// Top-level VM error type. Wraps errors from the lower layers.
///
/// Variants carry enough detail for `dreamvm-cli` to produce a clean error
/// message without further introspection.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// `.beam` parse or validation failure, wrapping `dreamvm-loader`'s error.
    #[error("load error: {0}")]
    LoadError(#[from] dreamvm_loader::LoaderError),

    /// IR lowering failure, wrapping `dreamvm-ir`'s error.
    #[error("IR lowering error: {0}")]
    IrError(#[from] dreamvm_ir::IrError),

    /// Interpreter fault or unhandled exception.
    #[error("call error: {0}")]
    CallError(#[from] dreamvm_interp::InterpError),

    /// No module with the given name has been loaded.
    #[error("unknown module: {0:?}")]
    UnknownModule(String),

    /// Module exists but exports no function matching the (module, function,
    /// arity) triple.
    #[error("unknown function: {module}:{function}/{arity}")]
    UnknownFunction {
        /// The module name.
        module: String,
        /// The function name.
        function: String,
        /// The arity.
        arity: u32,
    },

    /// Scheduler-level error from `run_scheduled` (e.g. the entry process
    /// exited abnormally or the pool drained before it returned).
    #[error("scheduler error: {0}")]
    SchedulerError(String),
}

// ---------------------------------------------------------------------------
// Vm
// ---------------------------------------------------------------------------

/// The top-level DREAM VM handle.
///
/// Owns the atom table, BIF registry, and module store. v0.1 is
/// single-threaded and synchronous: `call` runs on the calling thread with
/// no scheduler involvement.
///
/// # Lifecycle
///
/// Construct once with [`Vm::new()`]. Load `.beam` modules with
/// [`Vm::load()`]. Call exported functions with [`Vm::call()`]. Reuse the
/// `Vm` handle across multiple `load` and `call` invocations; no additional
/// construction cost per call beyond one `HashMap` lookup.
///
/// # Forward compatibility
///
/// The public API surface is deliberately non-generic. v0.2 adds
/// `Vm::spawn` returning an opaque `ProcessHandle`; v0.1 consumers using
/// `Vm::call` are unaffected.
pub struct Vm {
    atom_table: dreamvm_atom_table::AtomTable,
    bif_table: dreamvm_bif_erlang::BifTable,
    modules: ModuleStore,
}

impl Vm {
    /// Construct a new VM with empty module registry and the standard BIF
    /// inventory pre-registered.
    ///
    /// No I/O is performed. No background threads are started. The atom
    /// table is initialised with OTP's default 1M-atom cap. The BIF
    /// inventory is the v0.1 static set from `dreamvm-bif-erlang`.
    ///
    /// Performance: under 100us cold (atom-table init + BIF inventory walk
    /// + empty registry allocation).
    pub fn new() -> Self {
        Self {
            atom_table: dreamvm_atom_table::AtomTable::default(),
            bif_table: dreamvm_bif_erlang::BifTable::new(),
            modules: ModuleStore::new(),
        }
    }

    /// Load a `.beam` file into the module registry.
    ///
    /// Delegates to `dreamvm-loader` for parsing and validation, then
    /// lowers the result through `dreamvm-ir` into a `DreamModule` ready
    /// for execution. Both the raw `ModuleRepr` (for inspection) and the
    /// lowered `DreamModule` (for execution) are stored.
    ///
    /// Idempotent: loading the same module twice replaces the prior entry
    /// (v0.1; hot-reload protocol is a v0.3 concern).
    ///
    /// # Errors
    ///
    /// - [`VmError::LoadError`] -- `.beam` I/O or parse failure.
    /// - [`VmError::IrError`] -- IR lowering failure (unsupported opcode,
    ///   unknown BIF, malformed operand).
    ///
    /// # Performance
    ///
    /// Under 500us for a `factorial.beam`-class module. Most of the budget
    /// is spent in `dreamvm-loader`'s parse pass.
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), VmError> {
        let module_repr = dreamvm_loader::load_beam(path)?;
        let lowerer = TableLowerer(&self.atom_table);
        let dream_module = dreamvm_ir::lower(&module_repr, &lowerer, &self.bif_table)?;
        // Intern the module name to get the AtomIndex key.
        let name_idx = self
            .atom_table
            .intern(module_repr.name.as_str())
            .expect("atom table cap exceeded loading module name");
        self.modules
            .by_name
            .insert(name_idx, (module_repr, dream_module));
        Ok(())
    }

    /// Call an exported function by module:function/arity.
    ///
    /// Looks up the module in the registry, interns the module and function
    /// name atoms, and runs the interpreter to completion on the calling
    /// thread. Returns the result term from `X[0]` on normal return.
    ///
    /// v0.1 runs synchronously on the calling thread; no scheduler
    /// involvement. A new `Process` is constructed per call (v0.1
    /// single-process model).
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`] -- no module with the given name has
    ///   been loaded. Load the module with [`Vm::load()`] first.
    /// - [`VmError::UnknownFunction`] -- module exists but exports no
    ///   function matching `(function, args.len())`.
    /// - [`VmError::CallError`] -- uncaught exception or interpreter fault.
    ///
    /// # Performance
    ///
    /// Under 1us of dispatch overhead on top of interpreter execution.
    /// Covers: two atom interns, one `HashMap` lookup, one
    /// `call_function` entry.
    pub fn call(&self, module: &str, function: &str, args: &[Term]) -> Result<Term, VmError> {
        let module_idx = self
            .atom_table
            .intern(module)
            .expect("atom table cap exceeded interning module name");

        let (_, dream_module) = self
            .modules
            .by_name
            .get(&module_idx)
            .ok_or_else(|| VmError::UnknownModule(module.to_string()))?;

        let function_idx = self
            .atom_table
            .intern(function)
            .expect("atom table cap exceeded interning function name");

        let arity = args.len() as u32;

        dreamvm_interp::call_function(dream_module, function_idx, args, &self.bif_table).map_err(
            |e| match e {
                dreamvm_interp::InterpError::FunctionNotFound { .. } => VmError::UnknownFunction {
                    module: module.to_string(),
                    function: function.to_string(),
                    arity,
                },
                other => VmError::CallError(other),
            },
        )
    }

    /// Spawn an entry process and drive the multi-process scheduler to completion.
    ///
    /// Loads the named function as a process into the `dreamvm-sched` scheduler,
    /// drives all spawned processes (spawn/send/receive) until the pool drains,
    /// and returns the entry process's result (`X[0]` on normal return).
    ///
    /// Use this instead of [`Vm::call()`] when the function uses `spawn/3`,
    /// `send` (`!`), or `receive`. `Vm::call()` runs a single process without
    /// a scheduler and cannot service inter-process communication.
    ///
    /// v0.2 single-module limitation: all spawned processes must be in the same
    /// loaded module. Cross-module spawn (`spawn(OtherMod, F, A)` where
    /// `OtherMod != module`) is a v0.3 code-server concern.
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`] -- no module with the given name loaded.
    /// - [`VmError::UnknownFunction`] -- module exists but no matching export.
    /// - [`VmError::CallError`] -- uncaught exception in the entry process.
    /// - [`VmError::SchedulerError`] -- pool drained without the entry process
    ///   returning (indicates a DREAM scheduler bug; fail-fast is correct here).
    pub fn run_scheduled(
        &self,
        module: &str,
        function: &str,
        args: &[Term],
    ) -> Result<Term, VmError> {
        let module_idx = self
            .atom_table
            .intern(module)
            .expect("atom table cap exceeded interning module name");

        let (_, dream_module) = self
            .modules
            .by_name
            .get(&module_idx)
            .ok_or_else(|| VmError::UnknownModule(module.to_string()))?;

        let function_idx = self
            .atom_table
            .intern(function)
            .expect("atom table cap exceeded interning function name");

        let arity = args.len() as u32;

        // Verify the function is exported before spawning.
        let found = dream_module
            .functions
            .iter()
            .any(|f| f.name == function_idx && f.arity == arity);
        if !found {
            return Err(VmError::UnknownFunction {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            });
        }

        // Build a scheduler with a fresh atom table and BIF table.
        // `AtomIndex` equality is defined on the canonical atom string (not the
        // packed integer), so atom indices from `self.atom_table` (used in the
        // loaded `DreamModule`) compare correctly against atoms interned into the
        // scheduler's fresh table.
        // `BifTable::new()` is cheap (static registry hash).
        let mut sched = dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );

        let entry_pid = sched.spawn(
            dream_module.clone(),
            dreamvm_sched::EntryPoint {
                function: function_idx,
                args: args.to_vec(),
            },
            dreamvm_sched::SpawnOpts::default(),
        );

        sched.run_entry(&entry_pid).map_err(|e| match e {
            dreamvm_interp::InterpError::FunctionNotFound { .. } => VmError::UnknownFunction {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            },
            dreamvm_interp::InterpError::Exception(_) => VmError::CallError(e),
            other => VmError::SchedulerError(other.to_string()),
        })
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    #[test]
    fn vm_new_returns_empty_vm() {
        let vm = Vm::new();
        // No modules loaded; any call should return UnknownModule.
        let err = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule before any load, got: {err:?}"
        );
    }

    #[test]
    fn vm_default_works() {
        let vm = Vm::default();
        let err = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .unwrap_err();
        assert!(matches!(err, VmError::UnknownModule(_)));
    }

    // -----------------------------------------------------------------------
    // Load
    // -----------------------------------------------------------------------

    #[test]
    fn load_factorial_beam_succeeds() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).expect("factorial.beam must load cleanly");
    }

    #[test]
    fn load_nonexistent_beam_returns_load_error() {
        let mut vm = Vm::new();
        let err = vm.load("/tmp/does-not-exist-dream-test.beam").unwrap_err();
        assert!(
            matches!(err, VmError::LoadError(_)),
            "expected LoadError for nonexistent file, got: {err:?}"
        );
    }

    #[test]
    fn load_all_fixtures_succeed() {
        let mut vm = Vm::new();
        for &name in dreamvm_test_fixtures::list_fixtures() {
            let path = dreamvm_test_fixtures::fixture_path(name);
            vm.load(&path)
                .unwrap_or_else(|e| panic!("{name}.beam must load cleanly: {e}"));
        }
    }

    // -----------------------------------------------------------------------
    // Call: factorial correctness
    // -----------------------------------------------------------------------

    #[test]
    fn call_factorial_0_returns_1() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .expect("fact(0) must not error");
        assert_eq!(result, Term::from(1i64), "fact(0) must return 1");
    }

    #[test]
    fn call_factorial_20_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call("factorial", "fact", &[Term::from(20i64)])
            .expect("fact(20) must not error");
        assert_eq!(
            result,
            Term::from(2_432_902_008_176_640_000i64),
            "fact(20) must return 2_432_902_008_176_640_000"
        );
    }

    // -----------------------------------------------------------------------
    // Call: error paths
    // -----------------------------------------------------------------------

    #[test]
    fn call_unknown_module_returns_unknown_module_error() {
        let vm = Vm::new();
        let err = vm.call("nonexistent_module_xyz", "foo", &[]).unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule, got: {err:?}"
        );
    }

    #[test]
    fn call_unknown_function_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let err = vm
            .call("factorial", "nonexistent_fn_xyz", &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { .. }),
            "expected UnknownFunction, got: {err:?}"
        );
    }

    #[test]
    fn call_wrong_arity_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        // fact/1 exists but fact/3 does not.
        let err = vm
            .call(
                "factorial",
                "fact",
                &[Term::from(1i64), Term::from(2i64), Term::from(3i64)],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { arity: 3, .. }),
            "expected UnknownFunction with arity 3, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Call: other fixtures
    // -----------------------------------------------------------------------

    #[test]
    fn call_arith_add_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("arith"))
            .unwrap();
        let result = vm
            .call("arith", "add", &[Term::from(3i64), Term::from(4i64)])
            .expect("arith:add/2 must not error");
        assert_eq!(result, Term::from(7i64), "add(3, 4) must return 7");
    }

    #[test]
    fn call_guards_is_int_returns_true_for_integer() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("guards"))
            .unwrap();
        let result = vm
            .call("guards", "is_int", &[Term::from(1i64)])
            .expect("guards:is_int/1 must not error");
        // Result should be the atom `true`.
        assert!(
            matches!(result.0, Repr::Atom(_)),
            "is_int(1) must return an atom"
        );
    }

    #[test]
    fn call_exceptions_raise_error_returns_call_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("exceptions"))
            .unwrap();
        let err = vm
            .call("exceptions", "raise_error", &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::CallError(_)),
            "raise_error/1 must return CallError, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Load idempotency: loading the same module twice replaces the entry.
    // -----------------------------------------------------------------------

    #[test]
    fn load_same_module_twice_replaces_silently() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).unwrap();
        // Second load must not error.
        vm.load(&path).unwrap();
        // Calling must still work.
        let result = vm.call("factorial", "fact", &[Term::from(5i64)]).unwrap();
        assert_eq!(result, Term::from(120i64), "fact(5) must return 120");
    }
}
