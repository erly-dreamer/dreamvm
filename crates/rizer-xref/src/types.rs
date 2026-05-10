//! Public types for rizer-xref.
//!
//! `FunctionId` mirrors OTP's `xmfa()` shape. `arity: i32` lets the
//! -1 variable-arity sentinel round-trip without an `Option<u32>` conversion.

use rizer_symbols::Atom;

/// A function identity at the granularity xref operates on.
///
/// Mirrors OTP's `xmfa()` shape; `arity` is `i32` so the -1 sentinel
/// for "variable arity" is representable.
#[derive(Debug, Clone, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct FunctionId {
    /// Module that owns or defines this function.
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Arity; -1 is the OTP sentinel for variable arity.
    pub arity: i32,
}

/// One non-analysed module known to the analysis only by its export set.
///
/// Used for OTP stdlib, deps not in the analysed set, or any other
/// "we know it exists, here are its exports" entry.
pub struct LibraryModule {
    /// Module name.
    pub name: Atom,
    /// Known exports. Each `FunctionId.module` should equal `name`, and
    /// each `arity` must be non-negative -- the `-1` "variable arity"
    /// sentinel makes sense for OTP xref's caller-side tuples but has no
    /// meaning in a defining-module's export list. The analyser converts
    /// `arity` to `u32` internally; a negative value here would silently
    /// wrap to a large positive number and never match a real import.
    pub exports: Vec<FunctionId>,
}

/// A directed module-to-module call edge.
///
/// `from` is an analysed module; `to` is any module (analysed or library)
/// that `from` imports from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleEdge {
    /// The analysed module that calls into `to`.
    pub from: Atom,
    /// The module being called (may be analysed or library).
    pub to: Atom,
}

/// Results of a cross-reference analysis over a set of BEAM modules.
///
/// All vectors are sorted and duplicate-free, mirroring OTP xref's
/// "sorted, duplicate-free list" guarantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrefReport {
    /// Functions imported by analysed modules that resolve to no analysed
    /// module and no library module. The set excludes BIFs.
    pub undefined_functions: Vec<FunctionId>,

    /// Exports declared by analysed modules but imported by no other
    /// analysed module. Library modules are not consulted -- they are
    /// not callers we can see.
    pub unused_exports: Vec<FunctionId>,

    /// Imports whose target was marked deprecated via the `-deprecated(...)`
    /// attribute on the defining module.
    pub deprecated_functions: Vec<FunctionId>,

    /// Directed module-to-module edges derived from import tables. `from`
    /// is the analysed module; `to` is any module (analysed or library)
    /// that `from` calls.
    pub module_call_graph: Vec<ModuleEdge>,
}
