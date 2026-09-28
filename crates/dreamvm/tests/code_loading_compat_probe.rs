//! Compatibility coverage for the code-loading and `code:*` surface.
//!
//! Each test asserts the OTP return shape through real interpreted Erlang and
//! a `.beam` fixture compiled against the `mise.toml`-pinned OTP.
//!
//! Surfaces covered:
//!
//! - `code:add_path/1` with a non-existent directory returns
//!   `{error, bad_directory}`.
//!
//! - `code:load_binary/3` with a non-atom module argument raises
//!   `function_clause`.
//!
//! - `code:load_binary/3` with a non-binary byte argument raises
//!   `function_clause`.
//!
//! - `code:load_binary/3` installs a valid in-memory module and permits an
//!   immediate call to its exported function.
//!
//! - `code:load_file/1` reloads an already-loaded module and returns
//!   `{module, M}`.
//!
//! - `code:all_available/0` returns a proper list of
//!   `{Name, FilenameOrPreloaded, IsLoaded}` tuples.
//!
//! The installation is selected through `DREAM_OTP_ROOT` or the `erl` on
//! `PATH`. Release preflight requires the pinned version; ordinary local runs
//! report and skip an unavailable external toolchain.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
use dreamvm_sched::{RunResult, Scheduler, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

fn code_loading_tools(test: &str) -> Option<(PathBuf, PathBuf)> {
    let result = OtpInstallation::discover().and_then(|installation| {
        Ok((
            installation.executable("erlc")?,
            installation.app_ebin("stdlib")?,
        ))
    });
    match result {
        Ok(tools) => Some(tools),
        Err(error) => {
            eprintln!("SKIP {test}: {error}");
            None
        }
    }
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-clp-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

/// Drive a single `caller:f/1` arm and return the exit value.
/// Panics if the process raises an unhandled exception at the scheduler level.
fn run_arm_result(
    fixture_dir: &Path,
    extra_ebins: &[PathBuf],
    module_name: &str,
    arm: &str,
) -> EtfTerm {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in extra_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(fixture_dir.to_path_buf());

    let beam_name = format!("{module_name}.beam");
    let bytes =
        std::fs::read(fixture_dir.join(&beam_name)).unwrap_or_else(|_| panic!("read {beam_name}"));
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let f = sched.atom_table().intern("f").expect("intern f");
    let arg = erly_symbols::Atom::from_utf8(arm.as_bytes()).expect("atom");
    #[cfg(feature = "term-heap-kernel-migration")]
    let entry_point = sched
        .prepare_selected_direct_entry(f, &[EtfTerm::Atom(arg)])
        .expect("prepare selected code-loading arm");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let entry_point = EntryPoint {
        function: f,
        args: vec![Term::atom(arg)],
    };
    let entry = sched.spawn_activated_module(module, entry_point, SpawnOpts::default());

    let mut idle_parks = 0;
    for _ in 0..100_000 {
        match sched.run_one() {
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable code-loading reply");
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::dream_to_etf(&value).expect("portable code-loading reply");
            }
            RunResult::Exception(pid, exc) if pid == entry => {
                panic!("arm {arm} raised unhandled exception: {exc:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(
                    idle_parks <= 500,
                    "arm {arm}: scheduler stayed idle for five seconds"
                );
            }
            _ => idle_parks = 0,
        }
    }
    panic!("arm {arm} did not reach a terminal state")
}

fn as_atom(term: &EtfTerm) -> Option<String> {
    match term {
        EtfTerm::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "OTP ETF hex has even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

#[test]
fn load_binary_installs_valid_module_like_pinned_otp() {
    let Some((erlc, stdlib)) = code_loading_tools("load_binary_valid_module") else {
        return;
    };
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erl = otp.executable("erl").expect("pinned erl executable");
    let dir = unique_tmpdir("lb-valid");

    compile(
        &erlc,
        &dir,
        "clp_lb_target",
        "-module(clp_lb_target).\n-export([val/0]).\nval() -> 73.\n",
    );
    let bytes = std::fs::read(dir.join("clp_lb_target.beam")).expect("read target BEAM");
    let literal = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "-module(clp_lb_valid).\n-export([f/1]).\n\
         f(load) -> {{code:load_binary(clp_lb_target, \"memory.beam\", <<{literal}>>), \
         clp_lb_target:val()}};\n\
         f(integer_filename) -> {{code:load_binary(clp_lb_target, [-1], <<{literal}>>), \
         code:which(clp_lb_target), code:module_status(clp_lb_target)}}.\n"
    );
    compile(&erlc, &dir, "clp_lb_valid", &source);
    std::fs::remove_file(dir.join("clp_lb_target.beam"))
        .expect("target must only be available through load_binary");

    for arm in ["load", "integer_filename"] {
        let eval = format!(
            "Bin = term_to_binary(clp_lb_valid:f({arm})), \
             io:format(\"DREAM-CODE-ETF:~s~n\", [binary:encode_hex(Bin)]), halt()."
        );
        let output = Command::new(&erl)
            .arg("-noshell")
            .arg("-boot")
            .arg("no_dot_erlang")
            .arg("-pz")
            .arg(&dir)
            .arg("-eval")
            .arg(eval)
            .output()
            .expect("run pinned OTP code oracle");
        assert!(
            output.status.success(),
            "pinned OTP code oracle failed for {arm}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
        let hex = stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("DREAM-CODE-ETF:"))
            .unwrap_or_else(|| panic!("OTP emitted no marked ETF: {stdout}"));
        let expected = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP result");

        let actual = run_arm_result(&dir, std::slice::from_ref(&stdlib), "clp_lb_valid", arm);
        assert_eq!(actual, expected, "code:load_binary/3 diverged for {arm}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 1. code:add_path/1 with non-existent directory -> {error, bad_directory}
// ---------------------------------------------------------------------------

#[test]
fn add_path_nonexistent_dir_returns_error_bad_directory() {
    let Some((erlc, stdlib)) = code_loading_tools("add_path_nonexistent_dir") else {
        return;
    };

    let dir = unique_tmpdir("add-path");

    // Fixture: call code:add_path with a directory that definitely does not exist.
    let src = "-module(clp_add_path).\n\
        -export([f/1]).\n\
        f(bad_dir) ->\n\
            %% OTP 29.0.5: code:add_path(\"/no_such_dir\") => {error, bad_directory}\n\
            code:add_path(\"/no_such_dreamvm_compat_dir_zzz\").\n";
    compile(&erlc, &dir, "clp_add_path", src);

    let ebins = vec![stdlib];
    let result = run_arm_result(&dir, &ebins, "clp_add_path", "bad_dir");

    match &result {
        EtfTerm::Tuple(es) if es.len() == 2 => {
            assert_eq!(
                as_atom(&es[0]).as_deref(),
                Some("error"),
                "add_path(nonexist) must return {{error, ...}}"
            );
            assert_eq!(
                as_atom(&es[1]).as_deref(),
                Some("bad_directory"),
                "add_path(nonexist) must return {{error, bad_directory}}"
            );
        }
        other => panic!("add_path(nonexist): expected {{error, bad_directory}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 2. code:load_binary/3 with non-atom Module -> function_clause exception
// ---------------------------------------------------------------------------

#[test]
fn load_binary_nonatomic_module_raises_function_clause() {
    let Some((erlc, stdlib)) = code_loading_tools("load_binary_nonatomic_module") else {
        return;
    };

    let dir = unique_tmpdir("lb-nonmod");

    // Fixture: catch code:load_binary with a non-atom module.
    // OTP 29.0.5: `code:load_binary(123, "t", <<>>)` raises function_clause
    // (the `is_atom(Mod)` guard in code.erl:667 rejects it).
    let src = "-module(clp_lb_nonmod).\n\
        -export([f/1]).\n\
        f(non_atom_module) ->\n\
            %% Catch the exception; return the class+reason atom so the\n\
            %% Rust side can assert function_clause.\n\
            try code:load_binary(123, \"test\", <<>>) of\n\
                R -> {ok, R}\n\
            catch\n\
                error:function_clause -> function_clause;\n\
                Class:Reason -> {unexpected, Class, Reason}\n\
            end.\n";
    compile(&erlc, &dir, "clp_lb_nonmod", src);

    let ebins = vec![stdlib];
    let result = run_arm_result(&dir, &ebins, "clp_lb_nonmod", "non_atom_module");

    assert_eq!(
        as_atom(&result).as_deref(),
        Some("function_clause"),
        "code:load_binary(123, ...) must raise function_clause, got {result:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 3. code:load_binary/3 with non-binary Bin -> function_clause exception
// ---------------------------------------------------------------------------

#[test]
fn load_binary_nonbinary_bytes_raises_function_clause() {
    let Some((erlc, stdlib)) = code_loading_tools("load_binary_nonbinary_bytes") else {
        return;
    };

    let dir = unique_tmpdir("lb-nonbin");

    // Fixture: catch code:load_binary with a non-binary third arg.
    // OTP 29.0.5: `code:load_binary(foo, "t", not_a_binary)` raises
    // function_clause (the `is_binary(Bin)` guard in code.erl:667).
    let src = "-module(clp_lb_nonbin).\n\
        -export([f/1]).\n\
        f(non_binary_bytes) ->\n\
            try code:load_binary(some_mod, \"test\", not_a_binary) of\n\
                R -> {ok, R}\n\
            catch\n\
                error:function_clause -> function_clause;\n\
                Class:Reason -> {unexpected, Class, Reason}\n\
            end.\n";
    compile(&erlc, &dir, "clp_lb_nonbin", src);

    let ebins = vec![stdlib];
    let result = run_arm_result(&dir, &ebins, "clp_lb_nonbin", "non_binary_bytes");

    assert_eq!(
        as_atom(&result).as_deref(),
        Some("function_clause"),
        "code:load_binary(foo, .., not_a_binary) must raise function_clause, got {result:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 4. code:load_file/1 forces reload of already-loaded module
// ---------------------------------------------------------------------------

#[test]
fn load_file_forces_reload_of_already_loaded_module() {
    let Some((erlc, stdlib)) = code_loading_tools("load_file_forces_reload") else {
        return;
    };

    let dir = unique_tmpdir("load-file-reload");

    // Compile v2 of the target module (val() -> 99) onto disk FIRST so that
    // when `code:load_file` reads the .beam, it gets v2. Separately, we
    // pre-load v1 (val() -> 42) directly into the scheduler registry via
    // `register_module` before the Erlang process runs. This simulates
    // "module already loaded as v1; load_file should force-reload to v2."
    //
    // Without force-reload semantics (old ensure_loaded-based arm), load_file
    // would short-circuit and the module would remain as v1 (val() -> 42).
    // With force-reload (new arm), load_file reads the .beam from disk (v2)
    // and returns 99.

    // Compile v1 separately to get the bytes for pre-loading.
    let src_v1 = "-module(clp_reload_target).\n\
        -export([val/0]).\n\
        val() -> 42.\n";
    compile(&erlc, &dir, "clp_reload_target", src_v1);
    let v1_bytes = std::fs::read(dir.join("clp_reload_target.beam")).expect("read v1 bytes");

    // Overwrite disk with v2.
    let src_v2 = "-module(clp_reload_target).\n\
        -export([val/0]).\n\
        val() -> 99.\n";
    compile(&erlc, &dir, "clp_reload_target", src_v2);

    // Compile the fixture that calls load_file then invokes val/0.
    let fixture_src = "-module(clp_load_file_test).\n\
        -export([f/1]).\n\
        f(do_load_file) ->\n\
            {module, clp_reload_target} = code:load_file(clp_reload_target),\n\
            clp_reload_target:val().\n";
    compile(&erlc, &dir, "clp_load_file_test", fixture_src);

    // Build the scheduler, pre-load v1 into the registry, and put the
    // code path (with v2 on disk) where load_file can reach it.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    sched.code_path_mut().add_pathz(stdlib.clone());
    sched.code_path_mut().add_pathz(dir.clone());

    // Pre-load v1 into the scheduler's registry so it IS already loaded.
    let v1_repr = dreamvm_loader::parse_beam(&v1_bytes).expect("parse v1 .beam");
    let v1_dm: DreamModule = lower(&v1_repr, &dreamvm::build_bif_table()).expect("lower v1 module");
    let _v1 = sched
        .activate_portable_module(Arc::new(v1_dm))
        .expect("v1 portable module activates");

    // Load and register the fixture module.
    let fixture_bytes =
        std::fs::read(dir.join("clp_load_file_test.beam")).expect("read fixture .beam");
    let fixture_repr = dreamvm_loader::parse_beam(&fixture_bytes).expect("parse fixture");
    let fixture_dm: DreamModule =
        lower(&fixture_repr, &dreamvm::build_bif_table()).expect("lower fixture");
    let fixture_dm = sched
        .activate_portable_module(Arc::new(fixture_dm))
        .expect("portable test fixture activates");

    // Spawn and run the process.
    let f = sched.atom_table().intern("f").expect("intern f");
    let arm_atom = erly_symbols::Atom::from_utf8("do_load_file".as_bytes()).expect("atom");
    #[cfg(feature = "term-heap-kernel-migration")]
    let entry_point = sched
        .prepare_selected_direct_entry(f, &[EtfTerm::Atom(arm_atom)])
        .expect("prepare selected reload arm");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let entry_point = EntryPoint {
        function: f,
        args: vec![Term::atom(arm_atom)],
    };
    let entry = sched.spawn_activated_module(fixture_dm, entry_point, SpawnOpts::default());

    let mut result = None;
    let mut idle_parks = 0;
    for _ in 0..100_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Exception(pid, exc) if pid == entry => {
                panic!("load_file_forces_reload: unexpected exception {exc:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    let result = result.expect("process did not exit within budget");

    // force-reload should have picked up v2 (val() -> 99).
    #[cfg(feature = "term-heap-kernel-migration")]
    assert_eq!(
        result.as_portable_small(),
        Some(99),
        "code:load_file must force-reload the already-loaded module and return v2's val() = 99"
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    match result.view() {
        ReprView::Int(n) => assert_eq!(
            n, 99,
            "code:load_file must force-reload the already-loaded module and return v2's val() = 99"
        ),
        other => panic!("load_file_forces_reload: expected integer 99 (v2), got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 5. code:all_available/0 returns a proper list of 3-tuples
// ---------------------------------------------------------------------------

#[test]
fn all_available_returns_proper_3tuple_list() {
    let Some((erlc, stdlib)) = code_loading_tools("all_available_returns_three_tuples") else {
        return;
    };

    let dir = unique_tmpdir("all-available");

    // Fixture: call code:all_available/0 and validate the shape.
    // We check:
    //   - Result is a proper list
    //   - Each element is a 3-tuple {NameStr, Filename, IsLoaded}
    //   - element(1) is a charlist (list, not atom)
    //   - element(3) is a boolean atom (true | false)
    //
    // OTP 29.0.5 verified: first element is
    //   {"AlgorithmInformation-2009",
    //    ".../AlgorithmInformation-2009.beam", false}
    // and preloaded modules appear as e.g. {"erlang", preloaded, true}.
    let src = "-module(clp_all_avail).\n\
        -export([f/1]).\n\
        f(shape_check) ->\n\
            AA = code:all_available(),\n\
            %% must be a proper non-empty list\n\
            true = is_list(AA),\n\
            true = length(AA) > 0,\n\
            %% every element must be a 3-tuple\n\
            Triples = [X || X <- AA, tuple_size(X) =:= 3],\n\
            true = length(Triples) =:= length(AA),\n\
            %% element(1) must be a list (charlist), NOT an atom\n\
            Names = [element(1, X) || X <- AA],\n\
            AllNamesList = lists:all(fun is_list/1, Names),\n\
            true = AllNamesList,\n\
            %% element(3) must be a boolean\n\
            Bools = [element(3, X) || X <- AA],\n\
            AllBool = lists:all(fun(B) -> B =:= true orelse B =:= false end, Bools),\n\
            true = AllBool,\n\
            ok.\n";
    compile(&erlc, &dir, "clp_all_avail", src);

    let ebins = vec![stdlib];
    let result = run_arm_result(&dir, &ebins, "clp_all_avail", "shape_check");

    assert_eq!(
        as_atom(&result).as_deref(),
        Some("ok"),
        "code:all_available/0 shape check must return ok, got {result:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
