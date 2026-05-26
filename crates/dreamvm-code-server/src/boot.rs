//! Boot-script interpreter: parse + execute OTP `.boot` files.
//!
//! # What this module is
//!
//! OTP's `.boot` files (produced from `.script` files by `systools:make_boot/2`)
//! are ETF-encoded terms that contain the boot sequence for an Erlang node.
//! This module parses the ETF encoding and interprets the instruction sequence.
//!
//! # File format (OTP source: `init.erl:1317` -- `eval_script/2`)
//!
//! A `.boot` file is:
//! ```erlang
//! binary_to_term(File) == {script, {Name, Vsn}, [Instruction]}
//! ```
//!
//! Where each `Instruction` is one of:
//!
//! | OTP instruction         | DREAM action                                        |
//! |-------------------------|-----------------------------------------------------|
//! | `{preLoaded, [Mod]}`    | Register modules as pre-loaded stubs.               |
//! | `{progress, Info}`      | Emit a progress event (informational).              |
//! | `{path, [Dir]}`         | Record code path entries (informational at v0.3).   |
//! | `{primLoad, [Mod]}`     | Load listed modules from the code path.             |
//! | `{kernelProcess, Name, {Mod, Fun, Args}}` | Record a kernel-process entry.  |
//! | `{apply, {Mod, Fun, Args}}`               | Record an apply entry.          |
//! | `{kernel_load_completed}` | Transition from prim_load to code_server mode.    |
//! | `{stop, Reason}`        | Halt the boot sequence.                             |
//!
//! OTP source for each instruction: `init.erl::eval_script/2` lines 1317-1358.
//!
//! # v0.3 scope
//!
//! v0.3 parses the full instruction set and records each instruction in a
//! typed `BootInstruction` vector. `interpret_boot_script` drives the
//! interpreter with a `BootContext` trait that the caller provides. The
//! trait has one method per instruction type; v0.3 callers provide a
//! minimal implementation that handles `primLoad` (calls `CodeServer::load_module`)
//! and `kernelProcess` (records process entries). `apply` is executed
//! synchronously (calls a closure). Other instructions are informational.
//!
//! # ETF structure
//!
//! A `.boot` file contains ETF bytes (with the 131 version prefix used by
//! `term_to_binary/1`). We use `erly_etf::decode_with_prefix`. The top-level
//! term is:
//! ```text
//! {script, {Name, Vsn}, [Instruction]}
//! ```
//!
//! v0.3 does NOT validate `Name` / `Vsn`. Full `.rel` / `.script` coverage
//! defers to v0.4.

use erly_etf::{Term as EtfTerm, decode_with_prefix};
use erly_symbols::Atom;
use thiserror::Error;

// ---------------------------------------------------------------------------
// BootScriptError
// ---------------------------------------------------------------------------

/// Error produced while parsing or interpreting a `.boot` file.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum BootScriptError {
    /// ETF decode failed.
    #[error("ETF decode error: {0}")]
    EtfDecode(String),

    /// The top-level term did not match `{script, {Name, Vsn}, [Instructions]}`.
    #[error("unexpected top-level structure: {0}")]
    BadTopLevel(String),

    /// An instruction term had an unexpected shape.
    #[error("unrecognised boot instruction: {0}")]
    UnknownInstruction(String),

    /// An `apply` or `kernelProcess` instruction listed an MFA with bad shape.
    #[error("bad MFA in instruction: {0}")]
    BadMfa(String),

    /// A `primLoad` instruction failed to load a module (e.g. not found on
    /// the code path).
    ///
    /// Distinct from `BadMfa`: this is a load failure, not an MFA shape error.
    #[error("primLoad failed: {0}")]
    PrimLoadFailed(String),

    /// A `stop` instruction was encountered.
    #[error("boot script halted with reason: {0}")]
    Stopped(String),
}

// ---------------------------------------------------------------------------
// KernelProcessEntry
// ---------------------------------------------------------------------------

/// A `{kernelProcess, Name, {Mod, Fun, Args}}` instruction.
///
/// OTP: `init.erl:1348` -- `eval_script([{kernelProcess,Server,{Mod,Fun,Args}}|T])`.
/// In OTP this spawns a kernel process. In DREAM v0.3 the entry is recorded
/// for the scheduler to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelProcessEntry {
    /// The server registration name.
    pub name: Atom,
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arguments (as ETF terms; caller converts to DREAM terms).
    pub args: Vec<EtfTerm>,
}

// ---------------------------------------------------------------------------
// ApplyEntry
// ---------------------------------------------------------------------------

/// An `{apply, {Mod, Fun, Args}}` instruction.
///
/// OTP: `init.erl:1352` -- `eval_script([{apply,{Mod,Fun,Args}}|T])`.
/// Applied synchronously during boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyEntry {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arguments (as ETF terms).
    pub args: Vec<EtfTerm>,
}

// ---------------------------------------------------------------------------
// BootInstruction
// ---------------------------------------------------------------------------

/// A parsed boot-script instruction.
///
/// Covers the instructions defined in `init.erl::eval_script/2` (lines 1317-1358).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootInstruction {
    /// `{preLoaded, [Module]}` -- list of pre-loaded module names.
    ///
    /// OTP: `init.erl:1321`. In OTP these are already in the emulator; in
    /// DREAM v0.3 the list is recorded as "pre-loaded" stubs.
    PreLoaded(Vec<Atom>),

    /// `{progress, Info}` -- informational progress marker.
    ///
    /// OTP: `init.erl:1317`. Sent as `{BootPid, progress, Info}` to `init`.
    Progress(Atom),

    /// `{path, [Dir]}` -- code path entries.
    ///
    /// OTP: `init.erl:1323`. Passed to `erl_prim_loader:set_path/1`.
    /// DREAM v0.3 records these for informational purposes.
    Path(Vec<String>),

    /// `{primLoad, [Module]}` -- load listed modules.
    ///
    /// OTP: `init.erl:1338`. Loads modules via `erl_prim_loader`.
    /// DREAM v0.3 triggers `CodeServer::load_module` for each.
    PrimLoad(Vec<Atom>),

    /// `{kernelProcess, Name, {Mod, Fun, Args}}` -- spawn a kernel process.
    ///
    /// OTP: `init.erl:1348`. DREAM records the entry for the scheduler.
    KernelProcess(KernelProcessEntry),

    /// `{apply, {Mod, Fun, Args}}` -- invoke MFA synchronously.
    ///
    /// OTP: `init.erl:1352`. Applied before continuing the script.
    Apply(ApplyEntry),

    /// `{kernel_load_completed}` -- transition from primLoad to code_server mode.
    ///
    /// OTP: `init.erl:1336`. Signals that all kernel modules are now loaded.
    KernelLoadCompleted,

    /// `{stop, Reason}` -- halt the boot sequence.
    Stop(Atom),
}

// ---------------------------------------------------------------------------
// BootScript
// ---------------------------------------------------------------------------

/// A parsed OTP `.boot` file.
#[derive(Debug, Clone)]
pub struct BootScript {
    /// Boot script name (from the `{Name, Vsn}` tuple).
    pub name: String,
    /// Boot script version (from the `{Name, Vsn}` tuple).
    pub version: String,
    /// The instruction sequence.
    pub instructions: Vec<BootInstruction>,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse a `.boot` file from raw ETF bytes.
///
/// The `.boot` format is:
/// ```erlang
/// binary_to_term(Bytes) == {script, {Name, Vsn}, [Instruction]}
/// ```
///
/// OTP source: `systools.erl::make_boot/1` writes the script as a binary term.
/// `init.erl::eval_script/2` (lines 1317-1358) interprets each instruction.
pub fn parse_boot_script(bytes: &[u8]) -> Result<BootScript, BootScriptError> {
    let term = decode_with_prefix(bytes).map_err(|e| BootScriptError::EtfDecode(format!("{e}")))?;

    // Expect {script, {Name, Vsn}, [Instructions]}.
    let elems = match &term {
        EtfTerm::Tuple(e) if e.len() == 3 => e,
        other => {
            return Err(BootScriptError::BadTopLevel(format!(
                "expected 3-tuple, got {other:?}"
            )));
        }
    };

    // First element: atom `script`.
    match &elems[0] {
        EtfTerm::Atom(a) if a.as_str() == "script" => {}
        other => {
            return Err(BootScriptError::BadTopLevel(format!(
                "expected atom `script` at position 0, got {other:?}"
            )));
        }
    }

    // Second element: {Name, Vsn}.
    let (name, version) = match &elems[1] {
        EtfTerm::Tuple(nv) if nv.len() == 2 => {
            let name = etf_atom_or_str(&nv[0]).unwrap_or_else(|| "<unknown>".to_string());
            let vsn = etf_atom_or_str(&nv[1]).unwrap_or_else(|| "<unknown>".to_string());
            (name, vsn)
        }
        other => {
            return Err(BootScriptError::BadTopLevel(format!(
                "expected {{Name, Vsn}} at position 1, got {other:?}"
            )));
        }
    };

    // Third element: [Instruction].
    let instruction_terms = collect_list(&elems[2])
        .map_err(|e| BootScriptError::BadTopLevel(format!("instruction list: {e}")))?;

    let mut instructions = Vec::with_capacity(instruction_terms.len());
    for t in &instruction_terms {
        instructions.push(parse_instruction(t)?);
    }

    Ok(BootScript {
        name,
        version,
        instructions,
    })
}

/// Parse a single boot instruction term.
///
/// OTP source: `init.erl::eval_script/2` pattern-matches on each instruction.
fn parse_instruction(term: &EtfTerm) -> Result<BootInstruction, BootScriptError> {
    let elems = match term {
        EtfTerm::Tuple(e) if !e.is_empty() => e,
        other => {
            return Err(BootScriptError::UnknownInstruction(format!(
                "not a tagged tuple: {other:?}"
            )));
        }
    };

    let tag = match &elems[0] {
        EtfTerm::Atom(a) => a.as_str(),
        other => {
            return Err(BootScriptError::UnknownInstruction(format!(
                "instruction tag not an atom: {other:?}"
            )));
        }
    };

    match tag {
        "preLoaded" => {
            // {preLoaded, [Mod]}.
            // OTP: init.erl:1321 -- eval_script([{preLoaded,_}|T], Es) -> eval_script(T, Es).
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "preLoaded: expected 2-tuple".to_string(),
                ));
            }
            let mods = collect_atoms(&elems[1]).map_err(|e| {
                BootScriptError::UnknownInstruction(format!("preLoaded modules: {e}"))
            })?;
            Ok(BootInstruction::PreLoaded(mods))
        }

        "progress" => {
            // {progress, Info}.
            // OTP: init.erl:1317.
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "progress: expected 2-tuple".to_string(),
                ));
            }
            let info = match &elems[1] {
                EtfTerm::Atom(a) => a.clone(),
                other => {
                    return Err(BootScriptError::UnknownInstruction(format!(
                        "progress info not an atom: {other:?}"
                    )));
                }
            };
            Ok(BootInstruction::Progress(info))
        }

        "path" => {
            // {path, [Dir]}.
            // OTP: init.erl:1323.
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "path: expected 2-tuple".to_string(),
                ));
            }
            let dirs = collect_strings(&elems[1])
                .map_err(|e| BootScriptError::UnknownInstruction(format!("path dirs: {e}")))?;
            Ok(BootInstruction::Path(dirs))
        }

        "primLoad" => {
            // {primLoad, [Mod]}.
            // OTP: init.erl:1338.
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "primLoad: expected 2-tuple".to_string(),
                ));
            }
            let mods = collect_atoms(&elems[1]).map_err(|e| {
                BootScriptError::UnknownInstruction(format!("primLoad modules: {e}"))
            })?;
            Ok(BootInstruction::PrimLoad(mods))
        }

        "kernelProcess" => {
            // {kernelProcess, Name, {Mod, Fun, Args}}.
            // OTP: init.erl:1348.
            if elems.len() != 3 {
                return Err(BootScriptError::UnknownInstruction(
                    "kernelProcess: expected 3-tuple".to_string(),
                ));
            }
            let name = match &elems[1] {
                EtfTerm::Atom(a) => a.clone(),
                other => {
                    return Err(BootScriptError::BadMfa(format!(
                        "kernelProcess name not an atom: {other:?}"
                    )));
                }
            };
            let (module, function, args) = parse_mfa(&elems[2])?;
            Ok(BootInstruction::KernelProcess(KernelProcessEntry {
                name,
                module,
                function,
                args,
            }))
        }

        "apply" => {
            // {apply, {Mod, Fun, Args}}.
            // OTP: init.erl:1352.
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "apply: expected 2-tuple".to_string(),
                ));
            }
            let (module, function, args) = parse_mfa(&elems[1])?;
            Ok(BootInstruction::Apply(ApplyEntry {
                module,
                function,
                args,
            }))
        }

        "kernel_load_completed" => {
            // {kernel_load_completed}.
            // OTP: init.erl:1336.
            Ok(BootInstruction::KernelLoadCompleted)
        }

        "stop" => {
            // {stop, Reason}.
            if elems.len() != 2 {
                return Err(BootScriptError::UnknownInstruction(
                    "stop: expected 2-tuple".to_string(),
                ));
            }
            let reason = match &elems[1] {
                EtfTerm::Atom(a) => a.clone(),
                other => {
                    return Err(BootScriptError::UnknownInstruction(format!(
                        "stop reason not an atom: {other:?}"
                    )));
                }
            };
            Ok(BootInstruction::Stop(reason))
        }

        other => Err(BootScriptError::UnknownInstruction(format!(
            "unknown instruction tag: {other:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Interpretation
// ---------------------------------------------------------------------------

/// Context passed to `interpret_boot_script`.
///
/// The caller provides an implementation that handles `primLoad` and
/// `kernelProcess`. Other instructions are handled by the interpreter
/// directly (informational instructions) or produce errors (`stop`).
pub trait BootContext {
    /// Handle a `primLoad` instruction: load the listed modules.
    ///
    /// Returns an error string if loading fails; otherwise `Ok(())`.
    fn prim_load(&mut self, modules: &[Atom]) -> Result<(), String>;

    /// Handle a `kernelProcess` instruction: record the kernel process entry.
    fn kernel_process(&mut self, entry: &KernelProcessEntry);

    /// Handle an `apply` instruction: invoke MFA synchronously.
    ///
    /// Returns an error string if the apply fails; otherwise `Ok(())`.
    fn apply(&mut self, entry: &ApplyEntry) -> Result<(), String>;

    /// Handle a `progress` notification (informational).
    ///
    /// Default: no-op.
    fn progress(&mut self, _info: &Atom) {}

    /// Handle a `preLoaded` list (informational at v0.3).
    ///
    /// Default: no-op.
    fn pre_loaded(&mut self, _modules: &[Atom]) {}
}

/// Interpret a parsed `BootScript` against a `BootContext`.
///
/// Processes each instruction in order per `init.erl::eval_script/2`.
/// Returns `Err(BootScriptError::Stopped(_))` if a `{stop, Reason}` instruction
/// is encountered, `Ok(())` on normal completion.
///
/// OTP source: `init.erl:1317-1358` -- `eval_script/2`.
pub fn interpret_boot_script<C: BootContext>(
    script: &BootScript,
    ctx: &mut C,
) -> Result<(), BootScriptError> {
    for instr in &script.instructions {
        match instr {
            BootInstruction::PreLoaded(mods) => {
                ctx.pre_loaded(mods);
            }
            BootInstruction::Progress(info) => {
                ctx.progress(info);
            }
            BootInstruction::Path(_) => {
                // v0.3: path entries are informational only.
            }
            BootInstruction::PrimLoad(mods) => {
                ctx.prim_load(mods)
                    .map_err(BootScriptError::PrimLoadFailed)?;
            }
            BootInstruction::KernelProcess(entry) => {
                ctx.kernel_process(entry);
            }
            BootInstruction::Apply(entry) => {
                ctx.apply(entry)
                    .map_err(|e| BootScriptError::BadMfa(format!("apply: {e}")))?;
            }
            BootInstruction::KernelLoadCompleted => {
                // v0.3: informational; no prim_load vs code_server mode switch.
            }
            BootInstruction::Stop(reason) => {
                return Err(BootScriptError::Stopped(reason.as_str().to_string()));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ETF extraction helpers
// ---------------------------------------------------------------------------

/// Extract an atom as a string, or a list of small integers as a string (char list).
fn etf_atom_or_str(term: &EtfTerm) -> Option<String> {
    match term {
        EtfTerm::Atom(a) => Some(a.as_str().to_string()),
        EtfTerm::Binary(b) => String::from_utf8(b.clone()).ok(),
        EtfTerm::List { elements, tail } => {
            // Char list: list of SmallInteger bytes.
            if !matches!(tail.as_ref(), EtfTerm::Nil) {
                return None;
            }
            let bytes: Option<Vec<u8>> = elements
                .iter()
                .map(|e| match e {
                    EtfTerm::SmallInteger(b) => Some(*b),
                    _ => None,
                })
                .collect();
            bytes.and_then(|b| String::from_utf8(b).ok())
        }
        _ => None,
    }
}

/// Collect the elements of a proper list ETF term.
fn collect_list(term: &EtfTerm) -> Result<Vec<&EtfTerm>, String> {
    match term {
        EtfTerm::Nil => Ok(vec![]),
        EtfTerm::List { elements, tail } => {
            if !matches!(tail.as_ref(), EtfTerm::Nil) {
                return Err(format!("improper list: tail = {tail:?}"));
            }
            Ok(elements.iter().collect())
        }
        other => Err(format!("expected list, got {other:?}")),
    }
}

/// Collect a proper list of atoms.
fn collect_atoms(term: &EtfTerm) -> Result<Vec<Atom>, String> {
    let items = collect_list(term)?;
    items
        .iter()
        .map(|t| match t {
            EtfTerm::Atom(a) => Ok(a.clone()),
            other => Err(format!("expected atom in list, got {other:?}")),
        })
        .collect()
}

/// Collect a proper list of strings (atoms or char lists).
fn collect_strings(term: &EtfTerm) -> Result<Vec<String>, String> {
    let items = collect_list(term)?;
    items
        .iter()
        .map(|t| etf_atom_or_str(t).ok_or_else(|| format!("expected string, got {t:?}")))
        .collect()
}

/// Parse a `{Mod, Fun, Args}` MFA triple from an ETF term.
fn parse_mfa(term: &EtfTerm) -> Result<(Atom, Atom, Vec<EtfTerm>), BootScriptError> {
    let elems = match term {
        EtfTerm::Tuple(e) if e.len() == 3 => e,
        other => {
            return Err(BootScriptError::BadMfa(format!(
                "expected 3-tuple MFA, got {other:?}"
            )));
        }
    };

    let module = match &elems[0] {
        EtfTerm::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::BadMfa(format!(
                "MFA module not an atom: {other:?}"
            )));
        }
    };

    let function = match &elems[1] {
        EtfTerm::Atom(a) => a.clone(),
        other => {
            return Err(BootScriptError::BadMfa(format!(
                "MFA function not an atom: {other:?}"
            )));
        }
    };

    let args =
        collect_list(&elems[2]).map_err(|e| BootScriptError::BadMfa(format!("MFA args: {e}")))?;
    let args: Vec<EtfTerm> = args.into_iter().cloned().collect();

    Ok((module, function, args))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Term as EtfTerm, encode_with_prefix};
    use erly_symbols::Atom;

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn atom_term(s: &str) -> EtfTerm {
        EtfTerm::Atom(make_atom(s))
    }

    fn nil_list() -> EtfTerm {
        EtfTerm::Nil
    }

    fn list(elems: Vec<EtfTerm>) -> EtfTerm {
        EtfTerm::List {
            elements: elems,
            tail: Box::new(EtfTerm::Nil),
        }
    }

    // -----------------------------------------------------------------------
    // Build a minimal valid boot script term and encode it as ETF bytes.
    // -----------------------------------------------------------------------

    fn build_boot_term(instructions: Vec<EtfTerm>) -> EtfTerm {
        EtfTerm::Tuple(vec![
            atom_term("script"),
            EtfTerm::Tuple(vec![atom_term("test"), atom_term("1.0")]),
            list(instructions),
        ])
    }

    fn encode_boot(instructions: Vec<EtfTerm>) -> Vec<u8> {
        let term = build_boot_term(instructions);
        encode_with_prefix(&term)
    }

    // -----------------------------------------------------------------------
    // parse_boot_script: top-level structure
    // -----------------------------------------------------------------------

    #[test]
    fn parse_empty_instruction_list() {
        let bytes = encode_boot(vec![]);
        let script = parse_boot_script(&bytes).expect("must parse");
        assert_eq!(script.name, "test");
        assert_eq!(script.version, "1.0");
        assert!(script.instructions.is_empty());
    }

    #[test]
    fn parse_pre_loaded_instruction() {
        let instr = EtfTerm::Tuple(vec![
            atom_term("preLoaded"),
            list(vec![atom_term("erlang"), atom_term("init")]),
        ]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        assert_eq!(script.instructions.len(), 1);
        match &script.instructions[0] {
            BootInstruction::PreLoaded(mods) => {
                assert_eq!(mods.len(), 2);
                assert_eq!(mods[0].as_str(), "erlang");
                assert_eq!(mods[1].as_str(), "init");
            }
            other => panic!("expected PreLoaded, got {other:?}"),
        }
    }

    #[test]
    fn parse_progress_instruction() {
        let instr = EtfTerm::Tuple(vec![atom_term("progress"), atom_term("started")]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::Progress(info) => assert_eq!(info.as_str(), "started"),
            other => panic!("expected Progress, got {other:?}"),
        }
    }

    #[test]
    fn parse_prim_load_instruction() {
        let instr = EtfTerm::Tuple(vec![
            atom_term("primLoad"),
            list(vec![atom_term("kernel"), atom_term("stdlib")]),
        ]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::PrimLoad(mods) => {
                assert_eq!(mods[0].as_str(), "kernel");
                assert_eq!(mods[1].as_str(), "stdlib");
            }
            other => panic!("expected PrimLoad, got {other:?}"),
        }
    }

    #[test]
    fn parse_kernel_process_instruction() {
        let mfa = EtfTerm::Tuple(vec![atom_term("kernel"), atom_term("start"), nil_list()]);
        let instr = EtfTerm::Tuple(vec![
            atom_term("kernelProcess"),
            atom_term("kernel_sup"),
            mfa,
        ]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::KernelProcess(entry) => {
                assert_eq!(entry.name.as_str(), "kernel_sup");
                assert_eq!(entry.module.as_str(), "kernel");
                assert_eq!(entry.function.as_str(), "start");
                assert!(entry.args.is_empty());
            }
            other => panic!("expected KernelProcess, got {other:?}"),
        }
    }

    #[test]
    fn parse_apply_instruction() {
        let mfa = EtfTerm::Tuple(vec![
            atom_term("application"),
            atom_term("start_boot"),
            nil_list(),
        ]);
        let instr = EtfTerm::Tuple(vec![atom_term("apply"), mfa]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::Apply(entry) => {
                assert_eq!(entry.module.as_str(), "application");
                assert_eq!(entry.function.as_str(), "start_boot");
            }
            other => panic!("expected Apply, got {other:?}"),
        }
    }

    #[test]
    fn parse_kernel_load_completed() {
        let instr = EtfTerm::Tuple(vec![atom_term("kernel_load_completed")]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        assert_eq!(script.instructions[0], BootInstruction::KernelLoadCompleted);
    }

    #[test]
    fn parse_stop_instruction() {
        let instr = EtfTerm::Tuple(vec![atom_term("stop"), atom_term("shutdown")]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::Stop(reason) => assert_eq!(reason.as_str(), "shutdown"),
            other => panic!("expected Stop, got {other:?}"),
        }
    }

    #[test]
    fn parse_bad_top_level_fails() {
        // Not a tuple at all.
        let term = atom_term("notscript");
        let bytes = encode_with_prefix(&term);
        let err = parse_boot_script(&bytes).unwrap_err();
        assert!(matches!(err, BootScriptError::BadTopLevel(_)));
    }

    #[test]
    fn parse_wrong_script_tag_fails() {
        let term = EtfTerm::Tuple(vec![
            atom_term("notscript"),
            EtfTerm::Tuple(vec![atom_term("n"), atom_term("v")]),
            nil_list(),
        ]);
        let bytes = encode_with_prefix(&term);
        let err = parse_boot_script(&bytes).unwrap_err();
        assert!(matches!(err, BootScriptError::BadTopLevel(_)));
    }

    #[test]
    fn parse_unknown_instruction_fails() {
        let instr = EtfTerm::Tuple(vec![atom_term("totally_unknown"), atom_term("x")]);
        let bytes = encode_boot(vec![instr]);
        let err = parse_boot_script(&bytes).unwrap_err();
        assert!(matches!(err, BootScriptError::UnknownInstruction(_)));
    }

    // -----------------------------------------------------------------------
    // interpret_boot_script: basic interpreter
    // -----------------------------------------------------------------------

    struct RecordingCtx {
        pre_loaded: Vec<Vec<String>>,
        prim_loads: Vec<Vec<String>>,
        kernel_procs: Vec<String>,
        applies: Vec<String>,
        progress_events: Vec<String>,
    }

    impl RecordingCtx {
        fn new() -> Self {
            Self {
                pre_loaded: vec![],
                prim_loads: vec![],
                kernel_procs: vec![],
                applies: vec![],
                progress_events: vec![],
            }
        }
    }

    impl BootContext for RecordingCtx {
        fn prim_load(&mut self, modules: &[Atom]) -> Result<(), String> {
            self.prim_loads
                .push(modules.iter().map(|a| a.as_str().to_string()).collect());
            Ok(())
        }

        fn kernel_process(&mut self, entry: &KernelProcessEntry) {
            self.kernel_procs.push(entry.name.as_str().to_string());
        }

        fn apply(&mut self, entry: &ApplyEntry) -> Result<(), String> {
            self.applies.push(format!(
                "{}:{}",
                entry.module.as_str(),
                entry.function.as_str()
            ));
            Ok(())
        }

        fn progress(&mut self, info: &Atom) {
            self.progress_events.push(info.as_str().to_string());
        }

        fn pre_loaded(&mut self, modules: &[Atom]) {
            self.pre_loaded
                .push(modules.iter().map(|a| a.as_str().to_string()).collect());
        }
    }

    #[test]
    fn interpreter_drives_context_for_all_instructions() {
        let instructions = vec![
            EtfTerm::Tuple(vec![
                atom_term("preLoaded"),
                list(vec![atom_term("erlang")]),
            ]),
            EtfTerm::Tuple(vec![atom_term("progress"), atom_term("loading")]),
            EtfTerm::Tuple(vec![atom_term("primLoad"), list(vec![atom_term("kernel")])]),
            EtfTerm::Tuple(vec![
                atom_term("kernelProcess"),
                atom_term("code_server"),
                EtfTerm::Tuple(vec![atom_term("code"), atom_term("start"), nil_list()]),
            ]),
            EtfTerm::Tuple(vec![
                atom_term("apply"),
                EtfTerm::Tuple(vec![atom_term("app"), atom_term("boot"), nil_list()]),
            ]),
        ];
        let bytes = encode_boot(instructions);
        let script = parse_boot_script(&bytes).expect("must parse");

        let mut ctx = RecordingCtx::new();
        interpret_boot_script(&script, &mut ctx).expect("must succeed");

        assert_eq!(ctx.pre_loaded.len(), 1);
        assert_eq!(ctx.pre_loaded[0], vec!["erlang"]);
        assert_eq!(ctx.progress_events, vec!["loading"]);
        assert_eq!(ctx.prim_loads.len(), 1);
        assert_eq!(ctx.prim_loads[0], vec!["kernel"]);
        assert_eq!(ctx.kernel_procs, vec!["code_server"]);
        assert_eq!(ctx.applies, vec!["app:boot"]);
    }

    #[test]
    fn interpreter_stops_on_stop_instruction() {
        let instructions = vec![
            EtfTerm::Tuple(vec![atom_term("progress"), atom_term("started")]),
            EtfTerm::Tuple(vec![atom_term("stop"), atom_term("shutdown")]),
            // This apply must NOT be reached.
            EtfTerm::Tuple(vec![
                atom_term("apply"),
                EtfTerm::Tuple(vec![atom_term("m"), atom_term("f"), nil_list()]),
            ]),
        ];
        let bytes = encode_boot(instructions);
        let script = parse_boot_script(&bytes).expect("must parse");

        let mut ctx = RecordingCtx::new();
        let err = interpret_boot_script(&script, &mut ctx).unwrap_err();
        assert!(matches!(err, BootScriptError::Stopped(_)));
        // Only the progress event before stop must have fired.
        assert_eq!(ctx.progress_events, vec!["started"]);
        assert!(ctx.applies.is_empty());
    }

    #[test]
    fn interpreter_surfaces_prim_load_error() {
        struct FailCtx;
        impl BootContext for FailCtx {
            fn prim_load(&mut self, _: &[Atom]) -> Result<(), String> {
                Err("module not found".to_string())
            }
            fn kernel_process(&mut self, _: &KernelProcessEntry) {}
            fn apply(&mut self, _: &ApplyEntry) -> Result<(), String> {
                Ok(())
            }
        }

        let instr = EtfTerm::Tuple(vec![
            atom_term("primLoad"),
            list(vec![atom_term("no_such_module")]),
        ]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("parse");
        let err = interpret_boot_script(&script, &mut FailCtx).unwrap_err();
        assert!(
            matches!(err, BootScriptError::PrimLoadFailed(_)),
            "prim_load failure must surface as PrimLoadFailed, not BadMfa; got: {err:?}"
        );
    }
}
