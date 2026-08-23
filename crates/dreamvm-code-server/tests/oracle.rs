//! Differential oracle test for `dreamvm-code-server`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/code_server_oracle.toml`, iterates each entry,
//! and verifies DREAM's implementation matches the OTP-verified expected value.
//!
//! # Oracle curation policy
//!
//! PARTIAL regenerator (ADR 0008 amendment). The deterministic `code:` BIF
//! subset (the `otp_expr` entries: `which_absent`, `is_loaded_absent`,
//! `is_loaded_loaded`) is authored from the pinned OTP 29.0.5 by
//! `cargo xtask gen-code-server-oracle`; each projects a stable CLASSIFICATION
//! (never an absolute path) and is dispatched here against the real DREAM
//! `CodePath` / `CodeServer`. The remaining entries are `curated = true` with a
//! concrete `curated_reason` -- they assert DREAM-internal mechanisms (the
//! two-version model, the boot-script parser, on_load detection, registry
//! purge) whose OTP value is a semantic concept, not a scalar projectable from
//! a headless `code:` call. See `crates/xtask/src/oracle/code_server.rs`.
//!
//! # OTP citations
//!
//! - Two-version model: `code_server.erl::load_code/4`.
//! - Soft purge: `erts_code_purger.erl:144` -- `do_soft_purge/2`.
//! - Hard purge: `erts_code_purger.erl:120` -- `do_purge/2`.
//! - Boot-script parser: `init.erl:1317` -- `eval_script/2`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{
    BootInstruction, CodePath, CodeServer, LoadResult, PrepareCallablePurge, parse_boot_script,
};
use dreamvm_ir::{DreamModule, FunctionIr, Label};
use dreamvm_loader::LoadedModuleInfo;
use erly_etf::{Term as EtfTerm, encode_with_prefix};
use erly_symbols::Atom;

fn complete_old(server: &mut CodeServer, module: &Atom) {
    match server.prepare_old_callable_purge(module) {
        PrepareCallablePurge::Prepared(token) => server
            .complete_old_callable_purge(token)
            .expect("the exact prepared purge completes"),
        PrepareCallablePurge::NoOldGeneration => {}
        other => panic!("the oracle purge cannot start: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Oracle file schema
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct OracleEntry {
    name: String,
    oracle_tag: Option<String>,
    expected_value: Option<String>,
    #[allow(dead_code)]
    description: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct OracleProvenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_by: Option<String>,
    #[allow(dead_code)]
    note: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct OracleFile {
    provenance: OracleProvenance,
    entries: Vec<OracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn make_module(name: &str) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let at = AtomTable::default();
    let idx = at.intern(name).expect("intern");
    let dm = Arc::new(DreamModule::with_defaults(
        idx.clone(),
        vec![FunctionIr {
            name: idx,
            arity: 0,
            entry: Label(1),
        }],
        vec![],
        dreamvm_ir::LabelOffsets::new(),
    ));
    let info = LoadedModuleInfo {
        name: make_atom(name),
        md5: [0u8; 16],
        on_load: None,
    };
    (dm, info)
}

fn atom_etf(s: &str) -> EtfTerm {
    EtfTerm::Atom(make_atom(s))
}

fn nil() -> EtfTerm {
    EtfTerm::Nil
}

fn list(elems: Vec<EtfTerm>) -> EtfTerm {
    EtfTerm::List {
        elements: elems,
        tail: Box::new(EtfTerm::Nil),
    }
}

/// A char-list string term (`Name` / `Vsn` slots are Erlang strings, not
/// atoms, per the OTP `.boot` wire shape; erly-boot-script enforces this).
fn string_etf(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn build_boot(instructions: Vec<EtfTerm>) -> Vec<u8> {
    let term = EtfTerm::Tuple(vec![
        atom_etf("script"),
        EtfTerm::Tuple(vec![string_etf("mynode"), string_etf("1.0")]),
        list(instructions),
    ]);
    encode_with_prefix(&term)
}

// ---------------------------------------------------------------------------
// Dispatch oracle entries
// ---------------------------------------------------------------------------

fn dispatch_entry(entry: &OracleEntry) -> Option<String> {
    let tag = entry.oracle_tag.as_deref()?;

    let result = match tag {
        // ----- code: BIF subset (driveable otp_expr entries) -----
        // Each projects the BEAM-observable CLASSIFICATION OTP's headless
        // code: call yields -- never an absolute path -- run against the real
        // DREAM CodePath / CodeServer.
        "which_absent" => {
            // OTP code:which(absent) -> non_existing; DREAM CodePath::which
            // returns None for an absent module (an empty path has nothing).
            let cp = CodePath::new();
            match cp.which(&make_atom("no_such_module_xyz_qqq")) {
                None => "non_existing".to_string(),
                Some(_) => "beam_file_path".to_string(),
            }
        }

        "is_loaded_absent" => {
            // OTP code:is_loaded(absent) -> false; DREAM is_loaded -> false.
            let cs = CodeServer::new();
            if cs.is_loaded(&make_atom("no_such_module_xyz_qqq")) {
                "file_tuple".to_string()
            } else {
                "false".to_string()
            }
        }

        "is_loaded_loaded" => {
            // OTP code:is_loaded(Loaded) -> {file, _}; DREAM: load a module and
            // record a source path, then project the {file, _} shape. The path
            // itself is intentionally NOT compared (OTP/DREAM never agree).
            let mut cs = CodeServer::new();
            let (dm, repr) = make_module("loadedmod");
            cs.load_module(dm, repr);
            cs.set_source_path(&make_atom("loadedmod"), "/dream/loadedmod.beam".into());
            let loaded = cs.is_loaded(&make_atom("loadedmod"));
            let has_path = cs.source_path(&make_atom("loadedmod")).is_some();
            if loaded && has_path {
                "file_tuple".to_string()
            } else {
                "false".to_string()
            }
        }

        // ----- Two-version model -----
        "load_fresh" => {
            let mut cs = CodeServer::new();
            let (dm, repr) = make_module("mymod");
            let r = cs.load_module(dm, repr);
            match r {
                LoadResult::Loaded => "loaded".to_string(),
                LoadResult::Upgraded => "upgraded".to_string(),
                LoadResult::NotPurged => "not_purged".to_string(),
            }
        }

        "load_upgrade" => {
            // Load x once (Loaded), then again (Upgraded). Verify second load.
            let mut cs = CodeServer::new();
            let (dm1, r1) = make_module("x");
            cs.load_module(dm1, r1);
            let (dm2, r2) = make_module("x");
            let result = cs.load_module(dm2, r2);
            match result {
                LoadResult::Loaded => "loaded".to_string(),
                LoadResult::Upgraded => "upgraded".to_string(),
                LoadResult::NotPurged => "not_purged".to_string(),
            }
        }

        "load_not_purged" => {
            let mut cs = CodeServer::new();
            for _ in 0..2 {
                let (dm, repr) = make_module("x");
                cs.load_module(dm, repr);
            }
            let (dm, repr) = make_module("x");
            let result = cs.load_module(dm, repr);
            match result {
                LoadResult::Loaded => "loaded".to_string(),
                LoadResult::Upgraded => "upgraded".to_string(),
                LoadResult::NotPurged => "not_purged".to_string(),
            }
        }

        // ----- Boot-script parser -----
        "boot_pre_loaded" => {
            let instr = EtfTerm::Tuple(vec![
                atom_etf("preLoaded"),
                list(vec![atom_etf("erlang"), atom_etf("init")]),
            ]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse must succeed");
            match &script.instructions[0] {
                BootInstruction::PreLoaded(mods) if mods.len() == 2 => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_prim_load" => {
            let instr = EtfTerm::Tuple(vec![
                atom_etf("primLoad"),
                list(vec![atom_etf("kernel"), atom_etf("stdlib")]),
            ]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse must succeed");
            match &script.instructions[0] {
                BootInstruction::PrimLoad(mods) if mods[0].as_str() == "kernel" => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_progress" => {
            let instr = EtfTerm::Tuple(vec![atom_etf("progress"), atom_etf("started")]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse");
            match &script.instructions[0] {
                BootInstruction::Progress(info) if *info == atom_etf("started") => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_kernel_process" => {
            let mfa = EtfTerm::Tuple(vec![atom_etf("kernel"), atom_etf("start"), nil()]);
            let instr =
                EtfTerm::Tuple(vec![atom_etf("kernelProcess"), atom_etf("kernel_sup"), mfa]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse");
            match &script.instructions[0] {
                BootInstruction::KernelProcess(e) if e.name.as_str() == "kernel_sup" => {
                    "ok".to_string()
                }
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_apply" => {
            let mfa = EtfTerm::Tuple(vec![atom_etf("app"), atom_etf("boot"), nil()]);
            let instr = EtfTerm::Tuple(vec![atom_etf("apply"), mfa]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse");
            match &script.instructions[0] {
                BootInstruction::Apply(e) if e.module.as_str() == "app" => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_empty" => {
            let bytes = build_boot(vec![]);
            let script = parse_boot_script(&bytes).expect("parse");
            script.instructions.len().to_string()
        }

        "boot_path" => {
            // {path, [Dir]} -- OTP: init.erl:1323.
            let dir_chars: Vec<EtfTerm> = b"/usr/lib/erlang/lib"
                .iter()
                .map(|b| EtfTerm::SmallInteger(*b))
                .collect();
            let dir = EtfTerm::List {
                elements: dir_chars,
                tail: Box::new(EtfTerm::Nil),
            };
            let instr = EtfTerm::Tuple(vec![atom_etf("path"), list(vec![dir])]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse");
            match &script.instructions[0] {
                BootInstruction::Path(dirs) if dirs.len() == 1 => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_kernel_load_completed" => {
            // {kernel_load_completed} -- OTP: init.erl:1336.
            let instr = EtfTerm::Tuple(vec![atom_etf("kernel_load_completed")]);
            let bytes = build_boot(vec![instr]);
            let script = parse_boot_script(&bytes).expect("parse");
            match &script.instructions[0] {
                BootInstruction::KernelLoadCompleted => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        "boot_unknown_instruction_rejected" => {
            // `{stop, Reason}` is NOT in OTP's closed `eval_script/2` set
            // (init.erl:1317-1358 has no `stop` clause); a real boot file with
            // it fires 'unexpected command in bootfile'. erly-boot-script
            // rejects any tag outside the closed set, so the parse must error
            // rather than yield a fabricated `Stop` variant.
            let instr = EtfTerm::Tuple(vec![atom_etf("stop"), atom_etf("shutdown")]);
            let bytes = build_boot(vec![instr]);
            match parse_boot_script(&bytes) {
                Ok(_) => "unexpectedly_parsed".to_string(),
                Err(_) => "rejected".to_string(),
            }
        }

        // ----- on_load detection -----
        "on_load_attribute_detected" => {
            // OTP strips the on_load key from the Attr chunk and encodes an
            // on_load instruction in the Code chunk (beam_asm.erl:101-122);
            // the loader detects it there (emu_load.c:1474-1478). Detection
            // must read a real OTP-compiled module, not a synthetic Attr term.
            // Fixture: -on_load(init/0), compiled with the pinned OTP.
            let bytes = include_bytes!("fixtures/on_load_test.beam");
            let repr = dreamvm_loader::parse_beam(bytes).expect("on_load fixture parses");
            match repr.loaded_info().on_load {
                Some(mfa) if mfa.function.as_str() == "init" && mfa.arity == 0 => "ok".to_string(),
                other => format!("unexpected: {other:?}"),
            }
        }

        // ----- Purge registry operations -----
        // The live-frame DECISION lives in the interpreter-layer orchestrator
        // and is proven by the `purge_live_frame` differential oracle. Here the
        // registry's `remove_old` is exercised for the "nothing live in old"
        // cases (absent module, empty process table), where the orchestrator's
        // verdict is unconditionally "purge".
        "soft_purge_absent" => {
            let mut cs = CodeServer::new();
            // No old generation -> nothing to remove (no-op); OTP `soft_purge`
            // returns `true` for an unknown module.
            complete_old(&mut cs, &make_atom("ghost"));
            "true".to_string()
        }

        "soft_purge_no_consumers" => {
            let mut cs = CodeServer::new();
            for _ in 0..2 {
                let (dm, repr) = make_module("m");
                cs.load_module(dm, repr);
            }
            // No consumers -> the orchestrator's verdict is "purge"; the registry
            // removes the old generation.
            complete_old(&mut cs, &make_atom("m"));
            let old_gone = cs.entry(&make_atom("m")).unwrap().old.is_none();
            if old_gone { "true" } else { "false" }.to_string()
        }

        "hard_purge_clears_old" => {
            let mut cs = CodeServer::new();
            for _ in 0..2 {
                let (dm, repr) = make_module("m");
                cs.load_module(dm, repr);
            }
            complete_old(&mut cs, &make_atom("m"));
            // Verify old is gone.
            let old_gone = cs.entry(&make_atom("m")).unwrap().old.is_none();
            if old_gone { "true" } else { "false" }.to_string()
        }

        other => {
            panic!(
                "oracle entry {:?}: unknown oracle_tag {:?}",
                entry.name, other
            )
        }
    };

    Some(result)
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

#[test]
fn code_server_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/code_server_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: OracleFile =
        toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse oracle: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance mismatch"
    );

    let mut dispatched = 0usize;

    for entry in &oracle.entries {
        let got = match dispatch_entry(entry) {
            Some(v) => v,
            None => continue,
        };
        dispatched += 1;

        let expected = entry
            .expected_value
            .as_deref()
            .unwrap_or_else(|| panic!("oracle entry {:?}: expected_value missing", entry.name));

        assert_eq!(
            got,
            expected,
            "oracle entry {:?} (tag {:?}): expected {:?}, got {:?}",
            entry.name,
            entry.oracle_tag.as_deref().unwrap_or(""),
            expected,
            got
        );
    }

    eprintln!(
        "code_server_oracle_passes: {dispatched}/{} entries dispatched against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file parses cleanly.
#[test]
fn code_server_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/code_server_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: OracleFile =
        toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse oracle: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}
