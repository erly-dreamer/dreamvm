//! OTP `.boot` script projection over [`erly_release::boot_script`].
//!
//! ETF decoding, closed-set OTP instruction validation, and `$ROOT` / `$<Var>`
//! path expansion live in [`erly_release::boot_script`]. This module projects
//! [`erly_release::boot_script::BootScript`] into DREAM's [`BootScript`] and
//! [`BootInstruction`] types.

use std::path::PathBuf;

use erly_etf::Term as EtfTerm;
pub use erly_release::boot_script::ResolveError;
use erly_release::boot_script::resolve_path;
use erly_symbols::Atom;
use thiserror::Error;

/// Error produced while parsing a `.boot` file.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum BootScriptError {
    /// ETF decode or grammar error surfaced from `erly-boot-script`.
    #[error("boot script parse error: {0}")]
    EtfDecode(String),
}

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

/// A parsed OTP `.boot` file.
#[derive(Debug, Clone)]
pub struct BootScript {
    /// Boot script name from `{Name, Vsn}`.
    pub name: String,
    /// Boot script version from `{Name, Vsn}`.
    pub version: String,
    /// Instruction sequence in boot order.
    pub instructions: Vec<BootInstruction>,
}

impl BootScript {
    /// Raw directories named by `{path, [Dir]}` directives, in script order.
    pub fn path_dirs(&self) -> Vec<String> {
        self.instructions
            .iter()
            .filter_map(|i| match i {
                BootInstruction::Path(dirs) => Some(dirs.as_slice()),
                _ => None,
            })
            .flatten()
            .cloned()
            .collect()
    }

    /// Directories from `{path, [Dir]}` directives with `$ROOT` / `$<Var>`
    /// placeholders expanded via [`erly_release::boot_script::resolve_path`].
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError::UnboundVariable`] for the first unbound placeholder.
    pub fn resolved_path_dirs<'a, F>(&self, lookup: F) -> Result<Vec<PathBuf>, ResolveError>
    where
        F: Fn(&str) -> Option<&'a str>,
    {
        self.instructions
            .iter()
            .filter_map(|i| match i {
                BootInstruction::Path(dirs) => Some(dirs.as_slice()),
                _ => None,
            })
            .flatten()
            .map(|dir| resolve_path(dir, &lookup).map(PathBuf::from))
            .collect()
    }
}

/// Parse a `.boot` file from raw ETF bytes via [`erly_release::boot_script::parse_bytes`].
///
/// # Errors
///
/// Returns [`BootScriptError::EtfDecode`] when `bytes` is not a valid OTP `.boot` script.
pub fn parse_boot_script(bytes: &[u8]) -> Result<BootScript, BootScriptError> {
    let script = erly_release::boot_script::parse_bytes(bytes)
        .map_err(|e| BootScriptError::EtfDecode(e.to_string()))?;
    Ok(BootScript {
        name: script.name,
        version: script.vsn,
        instructions: script.instructions.into_iter().map(project_instr).collect(),
    })
}

fn project_instr(instr: erly_release::boot_script::Instruction) -> BootInstruction {
    use erly_release::boot_script::Instruction as EI;
    match instr {
        EI::PreLoaded(mods) => BootInstruction::PreLoaded(mods),
        EI::Progress(info) => BootInstruction::Progress(info),
        EI::Path(dirs) => BootInstruction::Path(dirs),
        EI::PrimLoad(mods) => BootInstruction::PrimLoad(mods),
        EI::KernelLoadCompleted => BootInstruction::KernelLoadCompleted,
        EI::KernelProcess { server, mfa } => BootInstruction::KernelProcess(KernelProcessEntry {
            name: server,
            module: mfa.module,
            function: mfa.function,
            args: mfa.args,
        }),
        EI::Apply(mfa) => BootInstruction::Apply(ApplyEntry {
            module: mfa.module,
            function: mfa.function,
            args: mfa.args,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Term as EtfTerm, encode_with_prefix};

    fn string_term(s: &str) -> EtfTerm {
        EtfTerm::List {
            elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        }
    }

    #[test]
    fn resolved_path_dirs_expands_placeholders_and_reports_unbound() {
        let boot = EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("script")),
            EtfTerm::Tuple(vec![string_term("test"), string_term("1.0")]),
            EtfTerm::List {
                elements: vec![EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("path")),
                    EtfTerm::List {
                        elements: vec![
                            string_term("$ROOT/lib/kernel/ebin"),
                            string_term("/abs/ebin"),
                        ],
                        tail: Box::new(EtfTerm::Nil),
                    },
                ])],
                tail: Box::new(EtfTerm::Nil),
            },
        ]);
        let script = parse_boot_script(&encode_with_prefix(&boot)).expect("valid boot script");
        let resolved = script
            .resolved_path_dirs(|v| (v == "ROOT").then_some("/otp"))
            .expect("ROOT bound");
        assert_eq!(
            resolved,
            vec![
                PathBuf::from("/otp/lib/kernel/ebin"),
                PathBuf::from("/abs/ebin")
            ]
        );
        let err = script.resolved_path_dirs(|_| None).unwrap_err();
        assert_eq!(err, ResolveError::UnboundVariable { var: "ROOT".into() });
    }
}
