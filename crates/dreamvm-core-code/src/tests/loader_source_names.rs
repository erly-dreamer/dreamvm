#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Loader source-name and companion-metadata contracts:
//! 1. Every BEAM module resolves `Line` wire index 0 (`LineFile::Source`) to
//!    `{module}.erl`, matching OTP's runtime `beamfile_read_lines` rather than
//!    leaking the compile host's `CInf` `source` path or promoting `-file(...)`
//!    attributes from `Abst`, `Dbgi`, or `Line` `fname_table` onto index 0.
//! 2. A malformed Gleam `.cache` sidecar names the cause class instead of one
//!    version-shaped text for every failure.

use std::path::Path;
use std::process::Command;

use crate::beam_loader::{BeamLoadError, load_beam_module, load_beam_module_with_gleam_cache};
use dreamvm_core_word::AtomTable;
use dreamvm_test::toolchain::OtpInstallation;
use erly_beam::ParsedBeam;

fn compile_erl(erl_path: &Path, extra_args: &[&str]) -> Vec<u8> {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .args(extra_args)
        .arg("-o")
        .arg(erl_path.parent().unwrap())
        .arg(erl_path)
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_path = erl_path.with_extension("beam");
    std::fs::read(&beam_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", beam_path.display()))
}

fn otp_stacktrace_loc(beam_path: &Path, module: &str, fun: &str) -> (String, u32) {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erl").expect("erl"))
        .arg("-noshell")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .arg("-eval")
        .arg(format!(
            "{{ok, Bin}} = file:read_file(\"{}\"), \
             {{module, {module}}} = code:load_binary({module}, \"{module}.beam\", Bin), \
             F = try {module}:{fun}(0) catch error:badarith:St -> \
                 {{{module}, {fun}, 1, Loc}} = lists:keyfind({module}, 1, St), \
                 {{proplists:get_value(file, Loc), proplists:get_value(line, Loc)}} \
             end, \
             io:format(\"~s|~p~n\", [element(1, F), element(2, F)]), \
             halt().",
            beam_path.display()
        ))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erl");
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8");
    let mut parts = stdout.trim().split('|');
    let file = parts.next().expect("file").to_owned();
    let line: u32 = parts.next().expect("line").parse().expect("line u32");
    assert!(
        parts.next().is_none(),
        "unexpected trailing output: {stdout}"
    );
    (file, line)
}

#[test]
fn erlang_line_tables_match_otp_line_chunk_vs_cinf_semantics() {
    // 1. When `erlc` compiles `"recorded_source_name.erl"` from `src_dir` (as
    //    OTP compiles `kernel`/`stdlib` modules), `CInf` still records the full
    //    absolute build-host path while the `Line` chunk leaves `fname_table`
    //    empty (`LineFile::Source`). `load_beam_module` must resolve wire index
    //    0 to `"recorded_source_name.erl"` rather than leaking `CInf`.
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src/nested");
    std::fs::create_dir_all(&src_dir).unwrap();
    let erl_path = src_dir.join("recorded_source_name.erl");
    std::fs::write(
        &erl_path,
        "-module(recorded_source_name).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .current_dir(&src_dir)
        .arg("+no_debug_info")
        .arg("recorded_source_name.erl")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc in src_dir");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_default = std::fs::read(src_dir.join("recorded_source_name.beam")).unwrap();
    let recorded = erl_path.to_str().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let module_default = load_beam_module(&beam_default, &atoms).unwrap();
    let files_default: Vec<&str> = module_default
        .line_files
        .iter()
        .filter_map(|file| core::str::from_utf8(file).ok())
        .collect();
    assert_eq!(files_default, vec!["recorded_source_name.erl"]);
    let (name_default, line_default) = (0..8)
        .find_map(|offset| {
            module_default.location_at_pc(module_default.functions[0].entry_pc + offset, 0)
        })
        .expect("an entry span for the single function");
    assert_eq!(name_default, "recorded_source_name.erl");
    assert!(line_default > 0);

    // 2. When `erlc` is given an explicit path, `erlc` places that path in the
    //    `Line` chunk's `fname_table` (`LineFile::Named(0)`), which is kept.
    let beam_named = compile_erl(&erl_path, &["+no_debug_info"]);
    let module_named = load_beam_module(&beam_named, &atoms).unwrap();
    let (name_named, line_named) = (0..8)
        .find_map(|offset| {
            module_named.location_at_pc(module_named.functions[0].entry_pc + offset, 0)
        })
        .expect("an entry span for the explicitly named compile");
    assert_eq!(name_named, recorded);
    assert!(line_named > 0);
}

#[test]
fn malformed_gleam_cache_names_its_cause_class() {
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("cache_error_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(cache_error_probe).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let beam = compile_erl(&erl_path, &[]);

    let atoms = AtomTable::with_bootstrap();
    let Err(BeamLoadError::MalformedOperand { op, detail }) =
        load_beam_module_with_gleam_cache(&beam, b"not a cache payload", &atoms)
    else {
        panic!("a malformed sidecar must fail the paired load");
    };
    assert_eq!(op, "gleam_cache");
    assert_eq!(
        detail,
        "malformed Gleam 1.19.2 .cache ModuleInterface payload"
    );
}

#[test]
fn oversized_gleam_cache_names_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("cache_limit_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(cache_limit_probe).\n-export([f/0]).\nf() -> ok.\n",
    )
    .unwrap();
    let beam = compile_erl(&erl_path, &[]);

    let oversized = vec![0u8; erly_syntax::gleam_cache::MAX_CACHE_BYTES + 1];
    let atoms = AtomTable::with_bootstrap();
    let Err(BeamLoadError::MalformedOperand { op, detail }) =
        load_beam_module_with_gleam_cache(&beam, &oversized, &atoms)
    else {
        panic!("an oversized sidecar must fail the paired load");
    };
    assert_eq!(op, "gleam_cache");
    assert_eq!(
        detail,
        "Gleam .cache ModuleInterface payload exceeds the size limit"
    );
}

#[test]
fn explicit_file_attribute_in_erl_module_preserves_index_zero_source_for_earlier_functions() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures/line_file_probe.beam");
    let beam = std::fs::read(&fixture_path)
        .unwrap_or_else(|e| panic!("read committed {}: {e}", fixture_path.display()));

    assert_eq!(
        otp_stacktrace_loc(&fixture_path, "line_file_probe", "first"),
        ("line_file_probe.erl".to_owned(), 8)
    );
    assert_eq!(
        otp_stacktrace_loc(&fixture_path, "line_file_probe", "second"),
        ("generated.ex".to_owned(), 22)
    );

    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).expect("load line_file_probe.beam");
    let first_atom = atoms.intern("first");
    let second_atom = atoms.intern("second");
    let first_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == first_atom && f.arity == 1)
        .expect("first/1");
    let second_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == second_atom && f.arity == 1)
        .expect("second/1");

    let first_loc = (0..16)
        .filter_map(|off| module.location_at_pc(first_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == 8)
        .expect("first/1 callsite span at line 8");
    let second_loc = (0..16)
        .filter_map(|off| module.location_at_pc(second_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == 22)
        .expect("second/1 callsite span at line 22");
    assert_eq!(first_loc, ("line_file_probe.erl", 8));
    assert_eq!(second_loc, ("generated.ex", 22));
}

#[test]
fn deterministic_debug_info_file_attribute_preserves_index_zero_source() {
    // Rebar3 and Mix compile `.erl` modules with `+deterministic +debug_info`,
    // emitting a `Dbgi` chunk while leaving `Line` wire index 0 as
    // `LineFile::Source`. Later `-file(...)` attributes inside `Dbgi` must not
    // overwrite wire index 0 for earlier functions.
    let src_fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/sources/line_file_probe.erl");
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("line_file_probe.erl");
    std::fs::copy(&src_fixture, &erl_path).unwrap();

    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .current_dir(dir.path())
        .args(["+deterministic", "+debug_info", "line_file_probe.erl"])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc +deterministic +debug_info");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_path = dir.path().join("line_file_probe.beam");
    let beam = std::fs::read(&beam_path).unwrap();
    let parsed = ParsedBeam::parse_executable(&beam).unwrap();
    assert!(parsed.chunk(b"Dbgi").is_some(), "Dbgi chunk must exist");

    assert_eq!(
        otp_stacktrace_loc(&beam_path, "line_file_probe", "first"),
        ("line_file_probe.erl".to_owned(), 8)
    );
    assert_eq!(
        otp_stacktrace_loc(&beam_path, "line_file_probe", "second"),
        ("generated.ex".to_owned(), 22)
    );

    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).expect("load Dbgi line_file_probe.beam");
    let first_atom = atoms.intern("first");
    let second_atom = atoms.intern("second");
    let first_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == first_atom && f.arity == 1)
        .expect("first/1");
    let second_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == second_atom && f.arity == 1)
        .expect("second/1");

    let first_loc = (0..16)
        .filter_map(|off| module.location_at_pc(first_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == 8)
        .expect("first/1 callsite span at line 8");
    let second_loc = (0..16)
        .filter_map(|off| module.location_at_pc(second_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == 22)
        .expect("second/1 callsite span at line 22");
    assert_eq!(first_loc, ("line_file_probe.erl", 8));
    assert_eq!(second_loc, ("generated.ex", 22));
}

#[test]
fn deterministic_header_file_restore_preserves_erl_module_basename_for_index_zero() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures/line_header_restore_probe.beam");
    let beam = std::fs::read(&fixture_path)
        .unwrap_or_else(|e| panic!("read committed {}: {e}", fixture_path.display()));

    assert_eq!(
        otp_stacktrace_loc(&fixture_path, "line_header_restore_probe", "boom"),
        ("line_header_restore_probe.erl".to_owned(), 44)
    );

    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).expect("load line_header_restore_probe.beam");
    let files: Vec<&str> = module
        .line_files
        .iter()
        .filter_map(|file| core::str::from_utf8(file).ok())
        .collect();
    assert_eq!(files, vec!["line_header_restore_probe.erl"]);

    let boom_atom = atoms.intern("boom");
    let boom_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == boom_atom && f.arity == 1)
        .expect("boom/1");
    let boom_loc = (0..16)
        .filter_map(|off| module.location_at_pc(boom_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == 44)
        .expect("boom/1 callsite span at line 44");
    assert_eq!(boom_loc, ("line_header_restore_probe.erl", 44));
}

#[test]
fn header_file_before_first_function_then_erl_restore_matches_otp_under_dbgi_and_abst() {
    // `first/1` sits under `-file("generated.ex", 1)` (`LineFile::Named(0)`),
    // while `second/1` restores `-file("header_then_restore.erl", 20)` which
    // `erlc` encodes as `Line` wire index 0 (`LineFile::Source`). Both `Dbgi`
    // and legacy `Abst` chunks must keep wire index 0 on `header_then_restore.erl`.
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("header_then_restore.erl");
    std::fs::write(
        &erl_path,
        "-module(header_then_restore).\n\
         -export([first/1, second/1]).\n\
         -file(\"generated.ex\", 1).\n\
         first(X) ->\n\
             1 div X.\n\
         -file(\"header_then_restore.erl\", 20).\n\
         second(X) ->\n\
             1 div X.\n",
    )
    .unwrap();

    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .current_dir(dir.path())
        .args(["+deterministic", "+debug_info", "header_then_restore.erl"])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dbgi_beam_path = dir.path().join("header_then_restore.beam");
    let abst_beam_path = dir.path().join("header_then_restore_abst.beam");

    let build_abst = Command::new(otp.executable("erl").expect("erl"))
        .arg("-noshell")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .arg("-eval")
        .arg(format!(
            "{{ok, Bin}} = file:read_file(\"{}\"), \
             {{ok, {{header_then_restore, [{{abstract_code, AbstTerm}}]}}}} = beam_lib:chunks(Bin, [abstract_code]), \
             {{ok, header_then_restore, Chunks}} = beam_lib:all_chunks(Bin), \
             ChunksNoDbgi = [C || {{Id, _}} = C <- Chunks, Id =/= \"Dbgi\", Id =/= \"Abst\"], \
             {{ok, OutBin}} = beam_lib:build_module(ChunksNoDbgi ++ [{{\"Abst\", term_to_binary(AbstTerm)}}]), \
             ok = file:write_file(\"{}\", OutBin), \
             halt().",
            dbgi_beam_path.display(),
            abst_beam_path.display()
        ))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("build Abst beam");
    assert!(
        build_abst.status.success(),
        "build Abst beam failed: {}",
        String::from_utf8_lossy(&build_abst.stderr)
    );

    let dbgi_beam = std::fs::read(&dbgi_beam_path).unwrap();
    let abst_beam = std::fs::read(&abst_beam_path).unwrap();
    assert!(
        ParsedBeam::parse_executable(&dbgi_beam)
            .unwrap()
            .chunk(b"Dbgi")
            .is_some()
    );
    assert!(
        ParsedBeam::parse_executable(&abst_beam)
            .unwrap()
            .chunk(b"Abst")
            .is_some()
    );

    for beam_path in [&dbgi_beam_path, &abst_beam_path] {
        let (otp_first_file, otp_first_line) =
            otp_stacktrace_loc(beam_path, "header_then_restore", "first");
        let (otp_second_file, otp_second_line) =
            otp_stacktrace_loc(beam_path, "header_then_restore", "second");
        assert_eq!(otp_first_file, "generated.ex");
        assert_eq!(otp_second_file, "header_then_restore.erl");

        let beam = std::fs::read(beam_path).unwrap();
        let atoms = AtomTable::with_bootstrap();
        let module = load_beam_module(&beam, &atoms).expect("load header_then_restore");
        let first_atom = atoms.intern("first");
        let second_atom = atoms.intern("second");
        let first_fn = module
            .functions
            .iter()
            .find(|f| f.fun_atom == first_atom && f.arity == 1)
            .expect("first/1");
        let second_fn = module
            .functions
            .iter()
            .find(|f| f.fun_atom == second_atom && f.arity == 1)
            .expect("second/1");

        let first_loc = (0..16)
            .filter_map(|off| module.location_at_pc(first_fn.entry_pc + off, 0))
            .find(|&(_, line)| line == otp_first_line)
            .expect("first/1 callsite span");
        let second_loc = (0..16)
            .filter_map(|off| module.location_at_pc(second_fn.entry_pc + off, 0))
            .find(|&(_, line)| line == otp_second_line)
            .expect("second/1 callsite span");
        assert_eq!(first_loc, (otp_first_file.as_str(), otp_first_line));
        assert_eq!(second_loc, (otp_second_file.as_str(), otp_second_line));
    }
}

#[test]
fn non_erl_cinf_source_with_empty_line_fname_table_keeps_module_erl_index_zero() {
    // Even if `CInf` carries `{source, "/build/host/secret/probe.ex"}`, when
    // the `Line` chunk `fname_table` is empty (wire index 0), OTP's
    // `beamfile_read_lines` resolves wire index 0 to `cinf_ex_wire0.erl` and
    // never leaks the `CInf` host path.
    let dir = tempfile::tempdir().unwrap();
    let erl_path = dir.path().join("cinf_ex_wire0.erl");
    std::fs::write(
        &erl_path,
        "-module(cinf_ex_wire0).\n\
         -export([boom/1]).\n\
         boom(X) ->\n\
             1 div X.\n",
    )
    .unwrap();

    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let out = Command::new(otp.executable("erlc").expect("erlc"))
        .current_dir(dir.path())
        .args(["+no_debug_info", "cinf_ex_wire0.erl"])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw_beam_path = dir.path().join("cinf_ex_wire0.beam");
    let patched_beam_path = dir.path().join("cinf_ex_wire0_patched.beam");

    let rewrite_cinf = Command::new(otp.executable("erl").expect("erl"))
        .arg("-noshell")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .arg("-eval")
        .arg(format!(
            "{{ok, Bin}} = file:read_file(\"{}\"), \
             {{ok, cinf_ex_wire0, Chunks}} = beam_lib:all_chunks(Bin), \
             NewCInf = term_to_binary([{{version, \"8.5\"}}, {{source, \"/build/host/secret/probe.ex\"}}, {{options, []}}]), \
             Chunks2 = [case Id of \"CInf\" -> {{\"CInf\", NewCInf}}; _ -> C end || {{Id, _}} = C <- Chunks], \
             {{ok, OutBin}} = beam_lib:build_module(Chunks2), \
             ok = file:write_file(\"{}\", OutBin), \
             halt().",
            raw_beam_path.display(),
            patched_beam_path.display()
        ))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("rewrite CInf chunk");
    assert!(
        rewrite_cinf.status.success(),
        "rewrite CInf failed: {}",
        String::from_utf8_lossy(&rewrite_cinf.stderr)
    );

    let beam = std::fs::read(&patched_beam_path).unwrap();
    let parsed = ParsedBeam::parse_executable(&beam).unwrap();
    assert!(
        parsed
            .lines()
            .transpose()
            .unwrap()
            .expect("Line chunk")
            .files
            .is_empty(),
        "fname_table must remain empty so instructions reference wire index 0"
    );

    let (otp_file, otp_line) = otp_stacktrace_loc(&patched_beam_path, "cinf_ex_wire0", "boom");
    assert_eq!((otp_file.as_str(), otp_line), ("cinf_ex_wire0.erl", 4));

    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).expect("load cinf_ex_wire0");
    let files: Vec<&str> = module
        .line_files
        .iter()
        .filter_map(|file| core::str::from_utf8(file).ok())
        .collect();
    assert_eq!(files, vec!["cinf_ex_wire0.erl"]);

    let boom_atom = atoms.intern("boom");
    let boom_fn = module
        .functions
        .iter()
        .find(|f| f.fun_atom == boom_atom && f.arity == 1)
        .expect("boom/1");
    let boom_loc = (0..16)
        .filter_map(|off| module.location_at_pc(boom_fn.entry_pc + off, 0))
        .find(|&(_, line)| line == otp_line)
        .expect("boom/1 callsite span");
    assert_eq!(boom_loc, ("cinf_ex_wire0.erl", 4));
}
