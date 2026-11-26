//! DREAM's boot instruction projection for composing OTP `init` boot scripts
//! in Rust.
//!
//! ETF decoding, closed-set OTP instruction validation, and `$ROOT` / `$<Var>`
//! path expansion live in [`erly_release::boot_script`], the owning parser.
//! This module defines the [`BootInstruction`] projection that host boot
//! composition uses to describe `{kernelProcess, ...}` and `{apply, ...}`
//! instructions without hand-building ETF terms.

use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// A `{kernelProcess, Name, {Mod, Fun, Args}}` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelProcessEntry {
    /// Registered server name.
    pub name: Atom,
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arguments as ETF terms.
    pub args: Vec<EtfTerm>,
}

/// An `{apply, {Mod, Fun, Args}}` instruction applied synchronously during boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyEntry {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arguments as ETF terms.
    pub args: Vec<EtfTerm>,
}

/// A parsed OTP `init:eval_script/2` instruction projected from [`erly_release::boot_script::Instruction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootInstruction {
    /// `{preLoaded, [Module]}`: pre-loaded module names.
    PreLoaded(Vec<Atom>),
    /// `{progress, Info}`: progress marker preserved verbatim for `init:get_status/0`.
    Progress(EtfTerm),
    /// `{path, [Dir]}`: code path entries.
    Path(Vec<String>),
    /// `{primLoad, [Module]}`: load listed modules.
    PrimLoad(Vec<Atom>),
    /// `{kernelProcess, Name, {Mod, Fun, Args}}`: spawn a kernel process.
    KernelProcess(KernelProcessEntry),
    /// `{apply, {Mod, Fun, Args}}`: invoke MFA synchronously.
    Apply(ApplyEntry),
    /// `{kernel_load_completed}`: transition from `primLoad` to `code_server` mode.
    KernelLoadCompleted,
}
