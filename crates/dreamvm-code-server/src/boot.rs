//! Boot-script interpreter: parse + execute OTP `.boot` files.
//!
//! # What this module is
//!
//! OTP's `.boot` files (produced from `.script` files by `systools:make_boot/2`)
//! are ETF-encoded terms that contain the boot sequence for an Erlang node.
//! DREAM reads them to install the initial module set in a defined order and
//! to seed the runtime code search path.
//!
//! # Parsing: delegated to `erly-boot-script`
//!
//! The ETF decode and the closed-set instruction grammar live in the
//! `erly-boot-script` crate (a typed view over the
//! `{script, {Name, Vsn}, Instructions}` triple). This module is the *DREAM
//! consumer*: it converts the typed `erly_boot_script::Instruction` set into
//! DREAM's `BootInstruction` and drives interpretation against a
//! [`BootContext`].
//!
//! The hand-rolled ETF parser that previously lived here (~330 lines of
//! tuple/list/atom extraction) was removed in the D1 migration: erly already
//! ships a verified, round-trip-tested, OTP-faithful `.boot` reader, and
//! re-implementing it here duplicated the wire-format knowledge for no gain.
//! See ADR 0010 ("CONSUME erly's artifact parsers; do NOT hand-roll parsers
//! that erly already ships").
//!
//! # Instruction set (OTP source: `init.erl::eval_script/2`, lines 1317-1358)
//!
//! `eval_script/2` accepts exactly seven instruction tags. `erly-boot-script`
//! models that closed set; any other tag surfaces as
//! `BootScriptError::EtfDecode` (carrying erly's `UnknownInstruction`). The
//! previous DREAM enum carried an eighth variant, `Stop`, that OTP's
//! `eval_script/2` has no clause for -- a `{stop, _}` term in a real `.boot`
//! file fires `'unexpected command in bootfile'`. That invented variant was
//! dropped in the migration (pre-1.0 dead-variant deletion).
//!
//! | OTP instruction         | DREAM action                                        |
//! |-------------------------|-----------------------------------------------------|
//! | `{preLoaded, [Mod]}`    | Register modules as pre-loaded stubs.               |
//! | `{progress, Info}`      | Emit a progress event (informational).              |
//! | `{path, [Dir]}`         | Record code path entries (resolved at v0.5/D1).     |
//! | `{primLoad, [Mod]}`     | Load listed modules from the code path.             |
//! | `{kernelProcess, Name, {Mod, Fun, Args}}` | Record a kernel-process entry.  |
//! | `{apply, {Mod, Fun, Args}}`               | Record an apply entry.          |
//! | `{kernel_load_completed}` | Transition from prim_load to code_server mode.    |
//!
//! # The `{path, [Dir]}` directive
//!
//! Through v0.4 the `path` instruction was informational only. Per ADR 0010,
//! D1 turns it into a real source for the runtime code path: callers harvest
//! the `Path` directives' directories -- with `$ROOT` / `$<Var>` placeholders
//! expanded via [`BootScript::resolved_path_dirs`] -- and feed them into
//! [`crate::code_path::CodePathSources::boot_paths`]. OTP's
//! `init.erl::eval_script` applies the `{path, Path}` arm to
//! `erl_prim_loader:set_path/1` (line 1323) unless a `-path` flag overrides
//! it (the `#es{path=false}` guard).

use std::path::PathBuf;

pub use erly_boot_script::ResolveError;
use erly_boot_script::resolve_path;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use thiserror::Error;

// ---------------------------------------------------------------------------
// BootScriptError
// ---------------------------------------------------------------------------

/// Error produced while parsing or interpreting a `.boot` file.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum BootScriptError {
    /// ETF decode or grammar error, surfaced from `erly-boot-script`.
    ///
    /// Covers a malformed top-level structure, an unrecognised instruction
    /// tag (anything outside the closed OTP set), a bad MFA shape, and raw
    /// ETF decode failures.
    #[error("boot script parse error: {0}")]
    EtfDecode(String),

    /// A `primLoad` instruction failed to load a module (e.g. not found on
    /// the code path).
    #[error("primLoad failed: {0}")]
    PrimLoadFailed(String),

    /// An `apply` instruction failed.
    #[error("apply failed: {0}")]
    ApplyFailed(String),
}

// ---------------------------------------------------------------------------
// KernelProcessEntry
// ---------------------------------------------------------------------------

/// A `{kernelProcess, Name, {Mod, Fun, Args}}` instruction.
///
/// OTP: `init.erl:1348` -- `eval_script([{kernelProcess,Server,{Mod,Fun,Args}}|T])`.
/// In OTP this spawns a kernel process. In DREAM the entry is recorded for the
/// scheduler to act on.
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
/// Covers the seven instructions defined in `init.erl::eval_script/2`
/// (lines 1317-1358). This is DREAM's projection of
/// `erly_boot_script::Instruction`; the MFA-bearing variants flatten erly's
/// `ApplyMfa` into explicit fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootInstruction {
    /// `{preLoaded, [Module]}` -- list of pre-loaded module names.
    ///
    /// OTP: `init.erl:1321`.
    PreLoaded(Vec<Atom>),

    /// `{progress, Info}` -- progress marker.
    ///
    /// OTP: `init.erl:1317-1319`. `Info` is an arbitrary `term()`: `eval_script`
    /// forwards it verbatim to `init`, which stores it as the `ProvidedStatus`
    /// half of `init:get_status/0` (documented `term()`, `init.erl:446,450`).
    /// In practice `systools` only emits atoms (`preloaded`,
    /// `kernel_load_completed`, `started`, ...), but a hand-written `.script`
    /// may carry any term, and `get_status/0` must report it unchanged --
    /// so we preserve the full term rather than coercing to an atom.
    Progress(EtfTerm),

    /// `{path, [Dir]}` -- code path entries.
    ///
    /// OTP: `init.erl:1323`. Passed to `erl_prim_loader:set_path/1`. D1
    /// harvests these into the runtime code path (ADR 0010).
    Path(Vec<String>),

    /// `{primLoad, [Module]}` -- load listed modules.
    ///
    /// OTP: `init.erl:1338`. DREAM triggers `BootContext::prim_load`.
    PrimLoad(Vec<Atom>),

    /// `{kernelProcess, Name, {Mod, Fun, Args}}` -- spawn a kernel process.
    ///
    /// OTP: `init.erl:1348`.
    KernelProcess(KernelProcessEntry),

    /// `{apply, {Mod, Fun, Args}}` -- invoke MFA synchronously.
    ///
    /// OTP: `init.erl:1352`.
    Apply(ApplyEntry),

    /// `{kernel_load_completed}` -- transition from primLoad to code_server mode.
    ///
    /// OTP: `init.erl:1336`.
    KernelLoadCompleted,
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

impl BootScript {
    /// All directories named by `{path, [Dir]}` directives, in script order.
    ///
    /// The dirs are *raw*: they may carry `$ROOT` / `$<Var>` placeholders
    /// that OTP expands at boot. Use [`resolved_path_dirs`](Self::resolved_path_dirs)
    /// to feed `CodePathSources::boot_paths` -- it expands those placeholders
    /// via erly's `resolve_path`.
    pub fn path_dirs(&self) -> Vec<String> {
        self.instructions
            .iter()
            .filter_map(|i| match i {
                BootInstruction::Path(dirs) => Some(dirs.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Every `{path, [Dir]}` directory with its `$ROOT` / `$<Var>`
    /// placeholders expanded, ready to feed
    /// [`CodePathSources::boot_paths`](crate::CodePathSources::boot_paths).
    ///
    /// OTP's boot scripts store path entries with a leading substitution
    /// placeholder (`"$ROOT/lib/kernel-9.2/ebin"`, `"$RELEASE_LIB/myapp/ebin"`).
    /// The running emulator expands them against the boot-var map -- `$ROOT`
    /// is `code:root_dir()`, the rest come from `-boot_var Key Value` -- in
    /// `init.erl::fix_path/2` -> `add_var/2`. This delegates that expansion to
    /// [`erly_boot_script::resolve_path`] (byte-for-byte add_var parity: leading
    /// `$` only, name up to the first `/`, `Value ++ "/" ++ Rest`), so DREAM
    /// does not fork the substitution.
    ///
    /// `lookup` maps a variable name (no leading `$`) to its binding; supply at
    /// minimum a `ROOT` binding. The first unbound placeholder stops resolution
    /// with [`ResolveError`], mirroring OTP's boot-time
    /// `exit(cannot expand $Var in bootfile)`. Entries without a placeholder
    /// pass through unchanged.
    pub fn resolved_path_dirs<'a, F>(&self, lookup: F) -> Result<Vec<PathBuf>, ResolveError>
    where
        F: Fn(&str) -> Option<&'a str>,
    {
        self.path_dirs()
            .iter()
            .map(|dir| resolve_path(dir, &lookup).map(PathBuf::from))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Parsing (delegated to erly-boot-script)
// ---------------------------------------------------------------------------

/// Parse a `.boot` file from raw ETF bytes.
///
/// Delegates the ETF decode and grammar to `erly_boot_script::parse_bytes`,
/// then projects the typed `erly_boot_script::BootScript` into DREAM's
/// `BootScript`.
///
/// OTP source: `systools.erl::make_boot/1` writes the script as a binary
/// term; `init.erl::eval_script/2` (lines 1317-1358) interprets it.
pub fn parse_boot_script(bytes: &[u8]) -> Result<BootScript, BootScriptError> {
    let script = erly_boot_script::parse_bytes(bytes)
        .map_err(|e| BootScriptError::EtfDecode(e.to_string()))?;
    Ok(project_script(script))
}

/// Project an `erly_boot_script::BootScript` into DREAM's `BootScript`.
fn project_script(script: erly_boot_script::BootScript) -> BootScript {
    BootScript {
        name: script.name,
        version: script.vsn,
        instructions: script.instructions.into_iter().map(project_instr).collect(),
    }
}

/// Project one `erly_boot_script::Instruction` into a `BootInstruction`.
fn project_instr(instr: erly_boot_script::Instruction) -> BootInstruction {
    use erly_boot_script::Instruction as EI;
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

// ---------------------------------------------------------------------------
// Interpretation
// ---------------------------------------------------------------------------

/// Context passed to `interpret_boot_script`.
///
/// The caller provides an implementation that handles `primLoad`,
/// `kernelProcess`, and `apply`. Informational instructions (`progress`,
/// `preLoaded`, `path`, `kernel_load_completed`) have default no-op handlers.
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

    /// Handle a `progress` notification.
    ///
    /// `info` is the verbatim `term()` from the `{progress, Info}` directive
    /// (OTP forwards it unchanged into `init:get_status/0`'s `ProvidedStatus`).
    ///
    /// Default: no-op.
    fn progress(&mut self, _info: &EtfTerm) {}

    /// Handle a `preLoaded` list (informational).
    ///
    /// Default: no-op.
    fn pre_loaded(&mut self, _modules: &[Atom]) {}

    /// Handle a `path` directive: code path entries to add.
    ///
    /// Default: no-op. Callers seeding the code path from a boot script
    /// typically harvest [`BootScript::path_dirs`] before interpretation
    /// rather than reacting here; this hook exists for callers that want to
    /// react in script order.
    fn path(&mut self, _dirs: &[String]) {}
}

/// Interpret a parsed `BootScript` against a `BootContext`.
///
/// Processes each instruction in order per `init.erl::eval_script/2`.
/// Returns `Ok(())` on completion. `primLoad` / `apply` failures surface as
/// `PrimLoadFailed` / `ApplyFailed`.
///
/// OTP source: `init.erl:1317-1358` -- `eval_script/2`.
pub fn interpret_boot_script<C: BootContext>(
    script: &BootScript,
    ctx: &mut C,
) -> Result<(), BootScriptError> {
    for instr in &script.instructions {
        match instr {
            BootInstruction::PreLoaded(mods) => ctx.pre_loaded(mods),
            BootInstruction::Progress(info) => ctx.progress(info),
            BootInstruction::Path(dirs) => ctx.path(dirs),
            BootInstruction::PrimLoad(mods) => {
                ctx.prim_load(mods)
                    .map_err(BootScriptError::PrimLoadFailed)?;
            }
            BootInstruction::KernelProcess(entry) => ctx.kernel_process(entry),
            BootInstruction::Apply(entry) => {
                ctx.apply(entry).map_err(BootScriptError::ApplyFailed)?;
            }
            BootInstruction::KernelLoadCompleted => {
                // Informational: DREAM does not model the prim_load vs
                // code_server mode switch separately.
            }
        }
    }
    Ok(())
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

    /// A char-list string term. The `{Name, Vsn}` slots in a `.boot` file are
    /// Erlang strings (not atoms); erly-boot-script enforces this.
    fn string_term(s: &str) -> EtfTerm {
        EtfTerm::List {
            elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        }
    }

    fn build_boot_term(instructions: Vec<EtfTerm>) -> EtfTerm {
        EtfTerm::Tuple(vec![
            atom_term("script"),
            EtfTerm::Tuple(vec![string_term("test"), string_term("1.0")]),
            list(instructions),
        ])
    }

    fn encode_boot(instructions: Vec<EtfTerm>) -> Vec<u8> {
        encode_with_prefix(&build_boot_term(instructions))
    }

    // -----------------------------------------------------------------------
    // parse_boot_script: top-level structure (delegated to erly-boot-script)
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
            BootInstruction::Progress(info) => {
                assert_eq!(
                    *info,
                    atom_term("started"),
                    "atom progress preserved verbatim"
                )
            }
            other => panic!("expected Progress, got {other:?}"),
        }
    }

    #[test]
    fn parse_progress_preserves_non_atom_term() {
        // A hand-written .script may carry a non-atom progress term. OTP forwards
        // it verbatim into init:get_status/0's ProvidedStatus, so DREAM must not
        // coerce it to an atom.
        let info = EtfTerm::Tuple(vec![atom_term("phase"), atom_term("two")]);
        let instr = EtfTerm::Tuple(vec![atom_term("progress"), info.clone()]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        match &script.instructions[0] {
            BootInstruction::Progress(got) => {
                assert_eq!(
                    *got, info,
                    "non-atom progress term preserved, not stringified"
                )
            }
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
    fn parse_path_instruction_collects_dirs() {
        // A {path, [Dir]} with a char-list dir.
        let dir_chars: Vec<EtfTerm> = b"/opt/lib/foo/ebin"
            .iter()
            .map(|b| EtfTerm::SmallInteger(*b))
            .collect();
        let dir = EtfTerm::List {
            elements: dir_chars,
            tail: Box::new(EtfTerm::Nil),
        };
        let instr = EtfTerm::Tuple(vec![atom_term("path"), list(vec![dir])]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");
        assert_eq!(script.path_dirs(), vec!["/opt/lib/foo/ebin".to_string()]);
    }

    /// The story a real OTP `start.boot` tells: a `{path, [...]}` list whose
    /// entries are `$ROOT/lib/<app>-<vsn>/ebin`. `resolved_path_dirs` must
    /// expand `$ROOT` to the live install root (`code:root_dir()`) so the
    /// entries name real ebin dirs the code path can load from -- matching
    /// what OTP's `init.erl::fix_path/2` produces at boot.
    #[test]
    fn resolved_path_dirs_expands_root_and_boot_vars_to_real_dirs() {
        let root_dir_term = |dir: &str| EtfTerm::List {
            elements: dir.bytes().map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        // A path list shaped like a real start.script: $ROOT for the OTP
        // libs, a $RELEASE_LIB -boot_var for a release app, and an absolute
        // path that must survive untouched.
        let instr = EtfTerm::Tuple(vec![
            atom_term("path"),
            list(vec![
                root_dir_term("$ROOT/lib/kernel-9.2/ebin"),
                root_dir_term("$ROOT/lib/stdlib-6.2/ebin"),
                root_dir_term("$RELEASE_LIB/myapp-1.0/ebin"),
                root_dir_term("/absolute/override/ebin"),
            ]),
        ]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");

        let lookup = |v: &str| match v {
            "ROOT" => Some("/usr/lib/erlang"),
            "RELEASE_LIB" => Some("/srv/rel/lib"),
            _ => None,
        };
        let resolved = script.resolved_path_dirs(lookup).expect("all vars bound");
        assert_eq!(
            resolved,
            vec![
                PathBuf::from("/usr/lib/erlang/lib/kernel-9.2/ebin"),
                PathBuf::from("/usr/lib/erlang/lib/stdlib-6.2/ebin"),
                PathBuf::from("/srv/rel/lib/myapp-1.0/ebin"),
                PathBuf::from("/absolute/override/ebin"),
            ]
        );
    }

    /// An unbound placeholder stops resolution with a value error, mirroring
    /// OTP's boot-time `exit(cannot expand $Var in bootfile)` -- the daemon
    /// degrades gracefully rather than the VM crashing.
    #[test]
    fn resolved_path_dirs_surfaces_unbound_variable() {
        let dir_term = |dir: &str| EtfTerm::List {
            elements: dir.bytes().map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        let instr = EtfTerm::Tuple(vec![atom_term("path"), list(vec![dir_term("$NOPE/ebin")])]);
        let bytes = encode_boot(vec![instr]);
        let script = parse_boot_script(&bytes).expect("must parse");

        let err = script
            .resolved_path_dirs(|v| (v == "ROOT").then_some("/usr/lib/erlang"))
            .expect_err("unbound $NOPE must error");
        assert_eq!(err, ResolveError::UnboundVariable { var: "NOPE".into() });
    }

    #[test]
    fn parse_bad_top_level_fails() {
        // Not a script tuple.
        let term = atom_term("notscript");
        let bytes = encode_with_prefix(&term);
        let err = parse_boot_script(&bytes).unwrap_err();
        assert!(matches!(err, BootScriptError::EtfDecode(_)));
    }

    #[test]
    fn parse_unknown_instruction_fails() {
        // `stop` is NOT in OTP's closed eval_script set; erly rejects it.
        let instr = EtfTerm::Tuple(vec![atom_term("stop"), atom_term("shutdown")]);
        let bytes = encode_boot(vec![instr]);
        let err = parse_boot_script(&bytes).unwrap_err();
        assert!(
            matches!(err, BootScriptError::EtfDecode(_)),
            "a tag outside the OTP closed set must be rejected, got: {err:?}"
        );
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
        paths: Vec<Vec<String>>,
    }

    impl RecordingCtx {
        fn new() -> Self {
            Self {
                pre_loaded: vec![],
                prim_loads: vec![],
                kernel_procs: vec![],
                applies: vec![],
                progress_events: vec![],
                paths: vec![],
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

        fn progress(&mut self, info: &EtfTerm) {
            let label = match info {
                EtfTerm::Atom(a) => a.as_str().to_string(),
                other => format!("{other:?}"),
            };
            self.progress_events.push(label);
        }

        fn pre_loaded(&mut self, modules: &[Atom]) {
            self.pre_loaded
                .push(modules.iter().map(|a| a.as_str().to_string()).collect());
        }

        fn path(&mut self, dirs: &[String]) {
            self.paths.push(dirs.to_vec());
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
            "prim_load failure must surface as PrimLoadFailed; got: {err:?}"
        );
    }
}
