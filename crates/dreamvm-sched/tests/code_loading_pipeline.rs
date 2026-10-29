#![cfg(feature = "beam")]

//! End-to-end proof of the code-loading pipeline BIFs:
//!   `erlang:prepare_loading/2`, `erlang:has_prepared_code_on_load/1`,
//!   `erlang:finish_loading/1`, `erlang:finish_after_on_load/2`.
//!
//! Drives the BIFs from real interpreted Erlang so the test exercises the
//! full CallExt + dispatch path. Skips when the `mise`-pinned OTP 28.3 `erlc`
//! is absent.
//!
//! Pipeline under test:
//!   1. `erlang:prepare_loading(Mod, Binary)` -> Handle
//!   2. `erlang:has_prepared_code_on_load(Handle)` -> false
//!   3. yield the running process so finish executes in a later scheduler slot
//!   4. `erlang:finish_loading([Handle])` -> ok
//!   5. `erlang:module_loaded(Mod)` -> true (verify the module landed)
//!
//! A separate test validates the public on-load continuation and publication.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;

use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};

use dreamvm_etf::owned_to_etf;
use erly_etf::Term;

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "strict_reload_target",
        function: "required",
        arity: 0,
    }
}

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "strict_ensure_target",
        function: "required",
        arity: 0,
    }
}

fn activate_code_wrappers(sched: &mut Scheduler) {
    for name in ["otp/erlang", "otp/code"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned code wrapper");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned code wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate pinned code wrapper");
    }
}

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn export_ext_binary_literal(module: &str, function: &str, arity: u8) -> String {
    let mut bytes = vec![131, 113, 119, module.len() as u8];
    bytes.extend_from_slice(module.as_bytes());
    bytes.extend_from_slice(&[119, function.len() as u8]);
    bytes.extend_from_slice(function.as_bytes());
    bytes.extend_from_slice(&[97, arity]);
    format!(
        "<<{}>>",
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn beam_binary_literal(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-code-loading-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

fn pinned_caller_result(dir: &Path, caller: &str) -> Term {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP oracle");
    let erl = otp.executable("erl").expect("pinned erl");
    let result_path = dir.join(format!("{caller}-otp-result.etf"));
    let path = result_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let eval = format!("ok=file:write_file(\"{path}\",term_to_binary({caller}:run())), halt().");
    let output = Command::new("timeout")
        .arg("10s")
        .arg(erl)
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", &eval])
        .output()
        .expect("run exact compiled caller on pinned OTP");
    assert!(
        output.status.success(),
        "pinned caller failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&result_path).expect("read pinned caller ETF result");
    erly_etf::decode_with_prefix(&bytes).expect("pinned caller emits its exact ETF result")
}

fn integer(value: &Term) -> Option<i64> {
    match value {
        Term::SmallInteger(value) => Some(i64::from(*value)),
        Term::Integer(value) => Some(i64::from(*value)),
        _ => None,
    }
}

fn tuple(value: &Term) -> Option<&[Term]> {
    match value {
        Term::Tuple(fields) => Some(fields),
        _ => None,
    }
}

fn singleton_list(value: Term, tail: Term) -> Term {
    Term::List {
        elements: vec![value],
        tail: Box::new(tail),
    }
}

fn drive_caller(dir: &Path, caller: &str) -> Term {
    drive_caller_with(dir, caller, |_| {})
}

fn drive_caller_with(dir: &Path, caller: &str, configure: impl FnOnce(&mut Scheduler)) -> Term {
    drive_caller_with_bif_table(dir, caller, BifTable::new(), configure)
}

fn drive_caller_with_bif_table(
    dir: &Path,
    caller: &str,
    mut bif_table: BifTable,
    configure: impl FnOnce(&mut Scheduler),
) -> Term {
    bif_table.extend_process_bif_resolver();
    let lowering_bif_table = bif_table.clone();
    let mut sched =
        Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
    activate_code_wrappers(&mut sched);
    configure(&mut sched);
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &lowering_bif_table).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return owned_to_etf(value).expect("decode selected caller result");
            }
            RunResult::Exception(pid, err) if pid == entry => match err {
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    let stack = format!("{:?}", owned_to_etf(stack));
                    panic!(
                        "entry raised {class:?}: {:?}; stack={}",
                        owned_to_etf(reason),
                        stack.chars().take(600).collect::<String>()
                    );
                }
                other => panic!("entry fault: {other:?}"),
            },
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 4000 slots")
}

#[test]
fn code_path_mutations_validate_directories_off_thread() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("path-mutations");
    let application_ebin = dir.join("sample-1.0").join("ebin");
    std::fs::create_dir_all(&application_ebin).expect("create application ebin");
    let missing = dir.join("missing");
    let source = format!(
        "-module(code_path_mutation_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {{code:add_patha(\"{}\"),\n\
               code:add_pathz(\"{}\"),\n\
               code:replace_path(sample, \"{}\")}}.\n",
        application_ebin.display(),
        missing.display(),
        application_ebin.display()
    );
    compile(&erlc, &dir, "code_path_mutation_caller", &source);

    let result = drive_caller(&dir, "code_path_mutation_caller");
    let fields = tuple(&result).expect("path operation result tuple");
    assert!(matches!(&fields[0], Term::Atom(value) if value.as_str() == "true"));
    let missing_error = tuple(&fields[1]).expect("missing path error tuple");
    assert!(matches!(&missing_error[0], Term::Atom(value) if value.as_str() == "error"));
    assert!(matches!(&missing_error[1], Term::Atom(value) if value.as_str() == "bad_directory"));
    assert!(matches!(&fields[2], Term::Atom(value) if value.as_str() == "true"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn erlang_loaded_returns_unique_sorted_module_atoms() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("erlang-loaded");
    compile(
        &erlc,
        &dir,
        "erlang_loaded_caller",
        "-module(erlang_loaded_caller).\n\
         -export([run/0]).\n\
         run() -> erlang:loaded().\n",
    );

    let result = drive_caller(&dir, "erlang_loaded_caller");
    let mut names = Vec::new();
    let Term::List { elements, tail } = &result else {
        panic!("erlang:loaded/0 returned a non-list: {result:?}");
    };
    assert_eq!(tail.as_ref(), &Term::Nil, "loaded module list is proper");
    for head in elements {
        let Term::Atom(module) = head else {
            panic!("erlang:loaded/0 returned a non-atom module");
        };
        names.push(module.as_str().to_owned());
    }

    assert!(names.iter().any(|name| name == "erlang"));
    assert!(names.iter().any(|name| name == "erlang_loaded_caller"));
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn code_path_queries_resolve_through_the_code_service() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("path-queries");
    compile(
        &erlc,
        &dir,
        "code_path_query_target",
        "-module(code_path_query_target).\n-export([value/0]).\nvalue() -> ok.\n",
    );
    std::fs::write(dir.join("sample.app"), b"{}.\n").expect("write app resource");
    compile(
        &erlc,
        &dir,
        "code_path_query_caller",
        "-module(code_path_query_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {is_list(code:which(code_path_query_target)),\n\
              is_list(code:where_is_file(\"sample.app\")),\n\
              code:which(code_path_query_missing)}.\n",
    );

    let result = drive_caller(&dir, "code_path_query_caller");
    let fields = tuple(&result).expect("path query result tuple");
    assert!(matches!(&fields[0], Term::Atom(value) if value.as_str() == "true"));
    assert!(matches!(&fields[1], Term::Atom(value) if value.as_str() == "true"));
    assert!(matches!(&fields[2], Term::Atom(value) if value.as_str() == "non_existing"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn code_path_service_rejects_non_otp_argument_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("path-argument-shapes");
    std::fs::write(
        dir.join("code.beam"),
        dreamvm_test_fixtures::fixture_bytes("otp/code"),
    )
    .expect("write committed OTP code.beam");
    compile(
        &erlc,
        &dir,
        "code_path_argument_caller",
        "-module(code_path_argument_caller).\n\
         -export([run/0]).\n\
         classify(Fun) ->\n\
             try Fun() of _ -> returned\n\
             catch error:function_clause -> function_clause\n\
             end.\n\
         run() ->\n\
             {classify(fun() -> code:add_patha(path_atom) end),\n\
              classify(fun() -> code:add_patha(<<\"path\">>) end),\n\
              classify(fun() -> code:add_patha(\"path\", invalid_cache) end),\n\
              classify(fun() -> code:where_is_file(file_atom) end),\n\
              classify(fun() -> code:where_is_file(<<\"file.app\">>) end),\n\
              classify(fun() -> code:replace_path(<<\"sample\">>, path_atom) end),\n\
              classify(fun() -> code:replace_path(sample, <<\"path\">>) end)}.\n",
    );

    let result =
        drive_caller_with_bif_table(&dir, "code_path_argument_caller", BifTable::new(), |_| {});
    let fields = tuple(&result).expect("argument classification tuple");
    assert_eq!(fields.len(), 7);
    assert!(fields.iter().all(|field| {
        matches!(&field, Term::Atom(value)
            if value.as_str() == "function_clause")
    }));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn strict_load_binary_rejection_keeps_the_good_generation_everywhere() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("strict-load-binary");

    compile(
        &erlc,
        &dir,
        "strict_reload_target",
        "-module(strict_reload_target).\n\
         -export([required/0, version/0]).\n\
         required() -> ok.\n\
         version() -> good.\n",
    );
    let good = std::fs::read(dir.join("strict_reload_target.beam")).expect("read good beam");
    compile(
        &erlc,
        &dir,
        "strict_reload_target",
        "-module(strict_reload_target).\n\
         -export([version/0]).\n\
         version() -> bad.\n",
    );
    let bad = std::fs::read(dir.join("strict_reload_target.beam")).expect("read bad beam");
    let binary = |bytes: &[u8]| {
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    let caller_src = format!(
        "-module(strict_reload_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Good = <<{}>>,\n\
             Bad = <<{}>>,\n\
             {{module, strict_reload_target}} =\n\
                 code:load_binary(strict_reload_target, good, Good),\n\
             Rejected = code:load_binary(strict_reload_target, bad, Bad),\n\
             {{Rejected, strict_reload_target:version(),\n\
               erlang:check_old_code(strict_reload_target)}}.\n",
        binary(&good),
        binary(&bad),
    );
    compile(&erlc, &dir, "strict_reload_caller", &caller_src);

    let value = drive_caller_with(&dir, "strict_reload_caller", |sched| {
        sched.native_import_state().set_strict_imports(true);
    });
    let expected = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("error")),
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("native_imports")),
                singleton_list(
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("strict_reload_target")),
                        Term::Atom(erly_symbols::Atom::known("required")),
                        Term::SmallInteger(0),
                    ]),
                    Term::Nil,
                ),
            ]),
        ]),
        Term::Atom(erly_symbols::Atom::known("good")),
        Term::Atom(erly_symbols::Atom::known("false")),
    ]);
    assert_eq!(value, expected);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_binary_auto_purge_preserves_metadata_and_validation_precedence() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-auto-purge-metadata");
    let mut versions = Vec::new();
    for version in 1..=4 {
        compile(
            &erlc,
            &dir,
            "load_binary_policy_target",
            &format!(
                "-module(load_binary_policy_target).\n\
                 -export([value/0]).\n\
                 value() -> {version}.\n"
            ),
        );
        versions.push(
            std::fs::read(dir.join("load_binary_policy_target.beam"))
                .expect("read policy target version"),
        );
    }
    let base = dir.join("load_binary_policy_target");
    let caller = format!(
        "-module(load_binary_policy_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B1 = <<{}>>, B2 = <<{}>>, B3 = <<{}>>, B4 = <<{}>>,\n\
             {{module, load_binary_policy_target}} =\n\
                 code:load_binary(load_binary_policy_target, \"one.beam\", B1),\n\
             {{module, load_binary_policy_target}} =\n\
                 code:load_binary(load_binary_policy_target, two_compiled, B2),\n\
             {{error, badfile}} =\n\
                 code:load_binary(load_binary_policy_target, malformed, <<0,1,2,3>>),\n\
             true = erlang:check_old_code(load_binary_policy_target),\n\
             2 = load_binary_policy_target:value(),\n\
             {{error, not_purged}} = code:load_file(load_binary_policy_target),\n\
             {{error, not_purged}} = code:load_abs(\"{}\"),\n\
             {{module, load_binary_policy_target}} =\n\
                 code:load_binary(load_binary_policy_target, \"three.beam\", B3),\n\
             \"three.beam\" = code:which(load_binary_policy_target),\n\
             {{file, \"three.beam\"}} = code:is_loaded(load_binary_policy_target),\n\
             {{module, load_binary_policy_target}} =\n\
                 code:load_binary(load_binary_policy_target, four_compiled, B4),\n\
             four_compiled = code:which(load_binary_policy_target),\n\
             {{file, four_compiled}} = code:is_loaded(load_binary_policy_target),\n\
             4 = load_binary_policy_target:value(),\n\
             ok.\n",
        beam_binary_literal(&versions[0]),
        beam_binary_literal(&versions[1]),
        beam_binary_literal(&versions[2]),
        beam_binary_literal(&versions[3]),
        base.display(),
    );
    compile(&erlc, &dir, "load_binary_policy_caller", &caller);

    let value = drive_caller(&dir, "load_binary_policy_caller");
    assert!(
        matches!(&value, Term::Atom(atom) if atom.as_str() == "ok"),
        "load-binary policy/metadata matrix failed: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_binary_auto_purge_runs_on_load_once_and_restores_failed_candidate() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-auto-purge-on-load");
    let sources = [
        "-module(load_binary_hook_target).\n-export([value/0]).\nvalue() -> 0.\n",
        "-module(load_binary_hook_target).\n-export([value/0]).\nvalue() -> 1.\n",
        "-module(load_binary_hook_target).\n\
         -on_load(init/0).\n-export([value/0]).\n\
         init() ->\n\
             Count = persistent_term:get({load_binary_hook_target, count}, 0),\n\
             persistent_term:put({load_binary_hook_target, count}, Count + 1), ok.\n\
         value() -> 2.\n",
        "-module(load_binary_hook_target).\n\
         -on_load(init/0).\n-export([value/0]).\n\
         init() -> persistent_term:put({load_binary_hook_target, failed}, ran), failed.\n\
         value() -> 3.\n",
    ];
    let mut versions = Vec::new();
    for source in sources {
        compile(&erlc, &dir, "load_binary_hook_target", source);
        versions.push(
            std::fs::read(dir.join("load_binary_hook_target.beam"))
                .expect("read hook target version"),
        );
    }
    let caller = format!(
        "-module(load_binary_hook_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B0 = <<{}>>, B1 = <<{}>>, B2 = <<{}>>, B3 = <<{}>>,\n\
             {{module, load_binary_hook_target}} =\n\
                 code:load_binary(load_binary_hook_target, \"zero.beam\", B0),\n\
             {{module, load_binary_hook_target}} =\n\
                 code:load_binary(load_binary_hook_target, \"one.beam\", B1),\n\
             {{module, load_binary_hook_target}} =\n\
                 code:load_binary(load_binary_hook_target, \"success.beam\", B2),\n\
             1 = persistent_term:get({{load_binary_hook_target, count}}),\n\
             {{error, on_load_failure}} =\n\
                 code:load_binary(load_binary_hook_target, failed_compiled, B3),\n\
             ran = persistent_term:get({{load_binary_hook_target, failed}}),\n\
             1 = persistent_term:get({{load_binary_hook_target, count}}),\n\
             2 = load_binary_hook_target:value(),\n\
             \"success.beam\" = code:which(load_binary_hook_target),\n\
             {{file, \"success.beam\"}} = code:is_loaded(load_binary_hook_target),\n\
             ok.\n",
        beam_binary_literal(&versions[0]),
        beam_binary_literal(&versions[1]),
        beam_binary_literal(&versions[2]),
        beam_binary_literal(&versions[3]),
    );
    compile(&erlc, &dir, "load_binary_hook_caller", &caller);

    let value = drive_caller(&dir, "load_binary_hook_caller");
    assert!(
        matches!(&value, Term::Atom(atom) if atom.as_str() == "ok"),
        "load-binary on_load terminal matrix failed: {value:?}"
    );
    // Reuse the same real failed candidate and successful predecessor. The
    // supervisor observes physical terminal delivery, not an injected result.
    let fatal_caller = format!(
        "-module(load_binary_hook_fatal_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B0 = <<{}>>, B1 = <<{}>>, B2 = <<{}>>, B3 = <<{}>>,\n\
             {{module, load_binary_hook_target}} = code:load_binary(load_binary_hook_target, \"zero.beam\", B0),\n\
             {{module, load_binary_hook_target}} = code:load_binary(load_binary_hook_target, \"one.beam\", B1),\n\
             {{module, load_binary_hook_target}} = code:load_binary(load_binary_hook_target, \"success.beam\", B2),\n\
             Parent = self(),\n\
             {{Worker, Ref}} = spawn_monitor(fun() ->\n\
                 true = register(load_binary_failed_client, self()),\n\
                 Result = code:load_binary(load_binary_hook_target, failed_compiled, B3),\n\
                 Parent ! {{after_load, Result}}\n\
             end),\n\
             Reason = receive {{'DOWN', Ref, process, Worker, Why}} -> Why end,\n\
             After = receive {{after_load, _}} -> sent after 0 -> none end,\n\
             {{Reason, After, load_binary_hook_target:value(),\n\
               persistent_term:get({{load_binary_hook_target, failed}}),\n\
               persistent_term:get({{load_binary_hook_target, count}})}}.\n",
        beam_binary_literal(&versions[0]),
        beam_binary_literal(&versions[1]),
        beam_binary_literal(&versions[2]),
        beam_binary_literal(&versions[3]),
    );
    compile(&erlc, &dir, "load_binary_hook_fatal_caller", &fatal_caller);
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    activate_code_wrappers(&mut sched);
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes =
        std::fs::read(dir.join("load_binary_hook_fatal_caller.beam")).expect("read fatal caller");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse fatal caller");
    let module = lower(&repr, &bifs).expect("lower fatal caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate fatal caller");
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let supervisor = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let client_name = sched
        .atom_table()
        .intern("load_binary_failed_client")
        .expect("intern client name");
    let mut injected = false;
    let mut terminal = None;
    for _ in 0..4_000 {
        if !injected {
            let client = sched.test_with_resident_ops(|ops| ops.whereis_name(&client_name));
            if let Some(dreamvm_process::RegName::Pid(client)) = client {
                // The window is the coordinator's unready reply, not where the
                // client currently holds the request: arrival intake may keep
                // it staged or install it, and either must settle.
                let waiting_client = sched
                    .test_with_resident(&client, |process| {
                        process.status == dreamvm_process::ProcessStatus::TrapWaiting
                            && process
                                .rare_opt()
                                .is_none_or(|rare| rare.pending_purge_scan.is_none())
                    })
                    .unwrap_or(false);
                let coordinator_wait = waiting_client
                    && sched.test_resident_pids().iter().any(|pid| {
                        sched
                            .test_with_resident(pid, |process| {
                                process
                                    .rare_opt()
                                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                                    .is_some_and(|scan| {
                                        scan.module.atom().as_str() == "load_binary_hook_target"
                                            && scan.replies.iter().any(|(target, wait)| {
                                                target == &client && !wait.is_ready()
                                            })
                                    })
                            })
                            .unwrap_or(false)
                    });
                if coordinator_wait {
                    // The coordinator installs this wait after committing the
                    // original CPC request. Its reply fence is still unsettled;
                    // the target may already have scanned and queued its reply.
                    // Admit the genuine kill before that coordinator settles.
                    sched
                        .dist_inbox_sender()
                        .push(dreamvm_resources::DistEvent::Exit {
                            to: client,
                            from: supervisor.clone(),
                            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                                dreamvm_resources::SelectedEtfExitReason::Kill,
                                None,
                            ),
                            link_exit: false,
                        });
                    injected = true;
                }
            }
        }
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == supervisor => {
                terminal = Some(owned_to_etf(value).expect("decode fatal supervisor result"));
                break;
            }
            RunResult::Exception(pid, error) if pid == supervisor => {
                panic!("fatal on-load supervisor raised: {error:?}");
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
    }
    assert!(
        injected,
        "fatal must arrive before the failed coordinator's CPC settles"
    );
    let expected = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::known("killed")),
        Term::Atom(erly_symbols::Atom::known("none")),
        Term::SmallInteger(2),
        Term::Atom(erly_symbols::Atom::known("ran")),
        Term::SmallInteger(1),
    ]);
    assert_eq!(
        terminal,
        Some(expected),
        "fatal on-load control dependency did not settle"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_binary_auto_purge_on_load_ets_lookup_keeps_argument_span() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-ets-on-load-argument-span");
    let key = "ets-literal-release-key".repeat(4);
    let old_literal = "old-module-literal".repeat(32);
    let sources = [
        format!(
            "-module(ets_load_hook_target).\n-export([value/0]).\nvalue() -> <<\"{old_literal}0\">>.\n"
        ),
        format!(
            "-module(ets_load_hook_target).\n-export([value/0]).\nvalue() -> <<\"{old_literal}1\">>.\n"
        ),
        format!(
            "-module(ets_load_hook_target).\n\
             -on_load(init/0).\n-export([value/0]).\n\
             init() ->\n\
                 [{{<<\"{key}\">>, ready}}] =\n\
                     ets:lookup(ets_load_hook_table, <<\"{key}\">>),\n\
                 ok.\n\
             value() -> 2.\n"
        ),
    ];
    let mut versions = Vec::new();
    for source in &sources {
        compile(&erlc, &dir, "ets_load_hook_target", source);
        versions.push(
            std::fs::read(dir.join("ets_load_hook_target.beam"))
                .expect("read ETS on-load target version"),
        );
    }
    let caller = format!(
        "-module(ets_load_hook_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             ets:new(ets_load_hook_table, [named_table, public, set]),\n\
             true = ets:insert(ets_load_hook_table, {{<<\"{key}\">>, ready}}),\n\
             B0 = <<{}>>, B1 = <<{}>>, B2 = <<{}>>,\n\
             R0 = code:load_binary(ets_load_hook_target, zero, B0),\n\
             R1 = code:load_binary(ets_load_hook_target, one, B1),\n\
             R2 = code:load_binary(ets_load_hook_target, on_load, B2),\n\
             {{R0, R1, R2, ets:lookup(ets_load_hook_table, <<\"{key}\">>),\n\
               ets_load_hook_target:value()}}.\n",
        beam_binary_literal(&versions[0]),
        beam_binary_literal(&versions[1]),
        beam_binary_literal(&versions[2]),
    );
    compile(&erlc, &dir, "ets_load_hook_caller", &caller);

    let expected = pinned_caller_result(&dir, "ets_load_hook_caller");
    let actual = drive_caller(&dir, "ets_load_hook_caller");
    assert_eq!(
        actual, expected,
        "selected ETS on_load call diverged from OTP"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_binary_self_old_holder_dies_only_after_retained_candidate_publishes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-self-old-holder");
    compile(
        &erlc,
        &dir,
        "load_binary_self_target",
        "-module(load_binary_self_target).\n\
         -export([value/0, hold/1]).\n\
         value() -> 1.\n\
         hold(Parent) ->\n\
             Parent ! {ready, self()},\n\
             receive {upgrade, Bin} ->\n\
                 Result = code:load_binary(load_binary_self_target, \"three.beam\", Bin),\n\
                 Parent ! {after_load, self(), Result},\n\
                 survived\n\
             end.\n",
    );
    let v1 = std::fs::read(dir.join("load_binary_self_target.beam")).expect("read self v1");
    compile(
        &erlc,
        &dir,
        "load_binary_self_target",
        "-module(load_binary_self_target).\n-export([value/0]).\nvalue() -> 2.\n",
    );
    let v2 = std::fs::read(dir.join("load_binary_self_target.beam")).expect("read self v2");
    compile(
        &erlc,
        &dir,
        "load_binary_self_target",
        "-module(load_binary_self_target).\n-export([value/0]).\nvalue() -> 3.\n",
    );
    let v3 = std::fs::read(dir.join("load_binary_self_target.beam")).expect("read self v3");
    let caller = format!(
        "-module(load_binary_self_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B1 = <<{}>>, B2 = <<{}>>, B3 = <<{}>>,\n\
             {{module, load_binary_self_target}} =\n\
                 code:load_binary(load_binary_self_target, \"one.beam\", B1),\n\
             Parent = self(),\n\
             {{Holder, Ref}} = spawn_monitor(fun() -> load_binary_self_target:hold(Parent) end),\n\
             receive {{ready, Holder}} -> ok end,\n\
             {{module, load_binary_self_target}} =\n\
                 code:load_binary(load_binary_self_target, \"two.beam\", B2),\n\
             Holder ! {{upgrade, B3}},\n\
             Reason = receive {{'DOWN', Ref, process, Holder, Why}} -> Why end,\n\
             After = receive {{after_load, Holder, _}} -> sent after 0 -> none end,\n\
             3 = load_binary_self_target:value(),\n\
             {{Reason, After}}.\n",
        beam_binary_literal(&v1),
        beam_binary_literal(&v2),
        beam_binary_literal(&v3),
    );
    compile(&erlc, &dir, "load_binary_self_caller", &caller);

    let value = drive_caller(&dir, "load_binary_self_caller");
    assert!(
        matches!(&value, Term::Tuple(fields) if fields.len() == 2
            && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "killed")
            && matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "none")),
        "self-old load published or resumed in the wrong order: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_binary_external_fatal_during_local_hard_scan_drains_before_post_call_code() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-external-fatal");
    compile(
        &erlc,
        &dir,
        "load_binary_exit_target",
        "-module(load_binary_exit_target).\n\
         -export([value/0, hold/1]).\n\
         value() -> 1.\n\
         hold(Parent) -> Parent ! holder_ready, receive stop -> ok end.\n",
    );
    let v1 = std::fs::read(dir.join("load_binary_exit_target.beam")).expect("read exit v1");
    compile(
        &erlc,
        &dir,
        "load_binary_exit_target",
        "-module(load_binary_exit_target).\n-export([value/0]).\nvalue() -> 2.\n",
    );
    let v2 = std::fs::read(dir.join("load_binary_exit_target.beam")).expect("read exit v2");
    compile(
        &erlc,
        &dir,
        "load_binary_exit_target",
        "-module(load_binary_exit_target).\n-export([value/0]).\nvalue() -> 3.\n",
    );
    let v3 = std::fs::read(dir.join("load_binary_exit_target.beam")).expect("read exit v3");
    let caller = format!(
        "-module(load_binary_exit_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B1 = <<{}>>, B2 = <<{}>>, B3 = <<{}>>,\n\
             {{module, load_binary_exit_target}} =\n\
                 code:load_binary(load_binary_exit_target, \"one.beam\", B1),\n\
             Parent = self(),\n\
             spawn(fun() -> load_binary_exit_target:hold(Parent) end),\n\
             receive holder_ready -> ok end,\n\
             {{module, load_binary_exit_target}} =\n\
                 code:load_binary(load_binary_exit_target, \"two.beam\", B2),\n\
             {{Worker, Ref}} = spawn_monitor(fun() ->\n\
                 Result = code:load_binary(load_binary_exit_target, \"three.beam\", B3),\n\
                 Parent ! {{after_load, Result}}\n\
             end),\n\
             Reason = receive {{'DOWN', Ref, process, Worker, Why}} -> Why end,\n\
             After = receive {{after_load, _}} -> sent after 0 -> none end,\n\
             {{Reason, After, load_binary_exit_target:value()}}.\n",
        beam_binary_literal(&v1),
        beam_binary_literal(&v2),
        beam_binary_literal(&v3),
    );
    compile(&erlc, &dir, "load_binary_exit_caller", &caller);

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    activate_code_wrappers(&mut sched);
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes = std::fs::read(dir.join("load_binary_exit_caller.beam")).expect("read caller");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact caller owner");
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let supervisor = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut injected = false;
    let value = (0..10_000).find_map(|_| {
        let result = sched.run_one();
        if !injected {
            let requester = sched.test_resident_pids().into_iter().find(|pid| {
                sched
                    .test_with_resident(pid, |process| {
                        process
                            .rare_opt()
                            .and_then(|rare| rare.pending_purge_scan.as_ref())
                            .is_some_and(|scan| {
                                scan.is_hard
                                    && scan.purpose
                                        == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary
                            })
                    })
                    .unwrap_or(false)
            });
            if let Some(requester) = requester {
                // Deliver a real direct fatal signal through selected ingress.
                // The immediate host close API intentionally skips trap barriers.
                sched
                    .dist_inbox_sender()
                    .push(dreamvm_resources::DistEvent::Exit {
                        to: requester,
                        from: supervisor.clone(),
                        envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                            dreamvm_resources::SelectedEtfExitReason::Kill,
                            None,
                        ),
                        link_exit: false,
                    });
                injected = true;
            }
        }
        match result {
            RunResult::Exited(pid, _, value) if pid == supervisor => {
                Some(owned_to_etf(value).expect("decode supervisor result"))
            }
            RunResult::Exception(pid, error) if pid == supervisor => {
                panic!("external-fatal supervisor raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => None,
        }
    });
    let value = value.unwrap_or_else(|| {
        panic!(
            "external-fatal supervisor did not terminate in 10,000 slots; {}",
            sched.render_process_snapshot()
        )
    });
    assert!(
        injected,
        "fixture must kill the requester during its hard scan"
    );
    assert!(
        matches!(&value, Term::Tuple(fields) if fields.len() == 3
            && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "killed")
            && matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "none")
            && matches!(&fields[2], Term::SmallInteger(3))),
        "external fatal exit overtook publication or post-call drain: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strict_ensure_loaded_rejection_removes_the_candidate_from_every_registry() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("strict-ensure-loaded");
    compile(
        &erlc,
        &dir,
        "strict_ensure_target",
        "-module(strict_ensure_target).\n\
         -export([wrong/0]).\n\
         wrong() -> bad.\n",
    );
    compile(
        &erlc,
        &dir,
        "strict_ensure_caller",
        "-module(strict_ensure_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Rejected = code:ensure_loaded(strict_ensure_target),\n\
             {Rejected, erlang:module_loaded(strict_ensure_target)}.\n",
    );

    let value = drive_caller_with(&dir, "strict_ensure_caller", |sched| {
        sched.native_import_state().set_strict_imports(true);
    });
    let expected = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("error")),
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("native_imports")),
                singleton_list(
                    Term::Tuple(vec![
                        Term::Atom(erly_symbols::Atom::known("strict_ensure_target")),
                        Term::Atom(erly_symbols::Atom::known("required")),
                        Term::SmallInteger(0),
                    ]),
                    Term::Nil,
                ),
            ]),
        ]),
        Term::Atom(erly_symbols::Atom::known("false")),
    ]);
    assert_eq!(value, expected);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Full pipeline: prepare -> has_on_load -> finish -> module_loaded.
///
/// The caller module reads the BEAM bytes of a second module off disk, runs
/// the pipeline BIFs, and returns the final `erlang:module_loaded/1` result.
/// We expect `true`.
///
/// NOTE: `finish_loading/1` commits the module to the `CodeServer`. The
/// `erlang:module_loaded/1` BIF checks both `module_table` (the dispatch
/// snapshot) and `code_server` (via `is_loaded`); the module lands in
/// `code_server` after `finish_loading`, so `module_loaded` must return
/// `true`.
#[test]
fn code_loading_pipeline_end_to_end() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pipeline");

    // Target module: a tiny module that will be loaded via the pipeline.
    compile(
        &erlc,
        &dir,
        "target_mod_pipeline",
        "-module(target_mod_pipeline).\n\
         -export([hello/0]).\n\
         hello() -> pipeline_ok.\n",
    );

    // Caller module: drives the pipeline BIFs and returns module_loaded result.
    // Reads the target module's BEAM bytes from a hardcoded path via
    // file:read_file/1. Since prim_file BIFs are available in the daemon but
    // not necessarily in unit tests, we use erlang:prepare_loading/2 directly
    // with the bytes pre-supplied via a binary literal embedded in the source.
    //
    // To avoid `file:read_file` dependency in this test, we write the target's
    // bytes as a literal inside the Erlang source. That's verbose, so instead
    // we parameterise: compile the caller with the target bytes as a module
    // attribute encoded as a string.
    let target_bytes =
        std::fs::read(dir.join("target_mod_pipeline.beam")).expect("read target .beam");

    // Build the Erlang binary literal string from the bytes.
    let byte_list: String = target_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();

    let caller_src = format!(
        "-module(code_pipeline_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             Handle = erlang:prepare_loading(target_mod_pipeline, Bytes),\n\
             _HasOnLoad = erlang:has_prepared_code_on_load(Handle),\n\
             _ = erlang:yield(),\n\
             ok = erlang:finish_loading([Handle]),\n\
             erlang:module_loaded(target_mod_pipeline).\n"
    );

    compile(&erlc, &dir, "code_pipeline_caller", &caller_src);

    let value = drive_caller(&dir, "code_pipeline_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "true",
            "module_loaded must return true after finish_loading"
        ),
        _ => panic!("expected true atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A sole on-load candidate remains private until its hook succeeds and
/// `finish_after_on_load/2` publishes that exact generation.
#[test]
fn raw_finish_loading_runs_public_on_load_continuation() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-after-on-load");

    compile(
        &erlc,
        &dir,
        "finish_after_target",
        "-module(finish_after_target).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() -> ok.\n\
         value() -> published.\n",
    );
    let target_bytes =
        std::fs::read(dir.join("finish_after_target.beam")).expect("read target .beam");
    let byte_list = target_bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");

    compile(
        &erlc,
        &dir,
        "finish_after_caller",
        &format!(
            "-module(finish_after_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Handle = erlang:prepare_loading(finish_after_target, <<{byte_list}>>),\n\
             {{on_load, [finish_after_target]}} = erlang:finish_loading([Handle]),\n\
             ok = erlang:call_on_load_function(finish_after_target),\n\
             true = erlang:finish_after_on_load(finish_after_target, true),\n\
             finish_after_target:value().\n"
        ),
    );

    let value = drive_caller(&dir, "finish_after_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "published",
            "finish_after_on_load returned before the candidate was published"
        ),
        _ => panic!("expected published atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Rejecting a completed on-load candidate returns `true` but keeps that
/// generation unpublished for the purger's subsequent `prepare_on_load` step.
#[test]
fn finish_after_on_load_false_keeps_the_candidate_unpublished() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-after-on-load-false");

    compile(
        &erlc,
        &dir,
        "finish_after_rejected",
        "-module(finish_after_rejected).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() -> ok.\n\
         value() -> unpublished.\n",
    );
    let target_bytes =
        std::fs::read(dir.join("finish_after_rejected.beam")).expect("read rejected target .beam");
    let byte_list = target_bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");

    compile(
        &erlc,
        &dir,
        "finish_after_rejected_caller",
        &format!(
            "-module(finish_after_rejected_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Handle = erlang:prepare_loading(finish_after_rejected, <<{byte_list}>>),\n\
             {{on_load, [finish_after_rejected]}} = erlang:finish_loading([Handle]),\n\
             ok = erlang:call_on_load_function(finish_after_rejected),\n\
             Result = erlang:finish_after_on_load(finish_after_rejected, false),\n\
             {{Result, erlang:module_loaded(finish_after_rejected)}}.\n"
        ),
    );

    let value = drive_caller(&dir, "finish_after_rejected_caller");
    match &value {
        Term::Tuple(values) if values.len() == 2 => {
            assert!(matches!(
                &values[0],
                Term::Atom(atom) if atom.as_str() == "true"
            ));
            assert!(matches!(
                &values[1],
                Term::Atom(atom) if atom.as_str() == "false"
            ));
        }
        _ => panic!("expected {{true,false}}, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `finish_loading/1` with an invalid handle (non-sentinel tuple) causes the
/// BIF to raise badarg, which propagates as an exception to the calling process.
#[test]
fn finish_loading_badarg_on_non_handle_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-loading-badarg");

    compile(
        &erlc,
        &dir,
        "finish_loading_badarg_caller",
        "-module(finish_loading_badarg_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erlang:finish_loading([{not_a_handle, foo, <<1,2,3>>}]) of\n\
                 V -> {unexpected, V}\n\
             catch\n\
                 error:badarg -> caught_badarg\n\
             end.\n",
    );

    let value = drive_caller(&dir, "finish_loading_badarg_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "caught_badarg",
            "finish_loading with invalid handle must raise badarg"
        ),
        _ => panic!("expected caught_badarg atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// An empty prepared-code batch is still one successful code-index flip.
#[test]
fn finish_loading_empty_batch_returns_ok() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("finish-loading-empty");

    compile(
        &erlc,
        &dir,
        "finish_loading_empty_caller",
        "-module(finish_loading_empty_caller).\n\
         -export([run/0]).\n\
         run() -> erlang:finish_loading([]).\n",
    );

    let value = drive_caller(&dir, "finish_loading_empty_caller");
    match &value {
        Term::Atom(atom) => assert_eq!(atom.as_str(), "ok"),
        _ => panic!("expected ok atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:root_dir/0` returns a non-empty charlist.
///
/// We cannot assert an exact path (it varies by machine and install), but
/// the result must be a non-empty charlist -- not an error tuple, not an atom.
/// The test also verifies that `code:lib_dir/0` is root_dir ++ "/lib".
#[test]
fn code_root_dir_and_lib_dir_return_strings() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("root-dir");

    compile(
        &erlc,
        &dir,
        "root_dir_caller",
        "-module(root_dir_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Root = code:root_dir(),\n\
             Lib  = code:lib_dir(),\n\
             %% Root must be a non-empty list (charlist) and Lib = Root ++ \"/lib\".\n\
             true = is_list(Root),\n\
             true = length(Root) > 0,\n\
             true = is_list(Lib),\n\
             true = Lib =:= Root ++ \"/lib\",\n\
             ok.\n",
    );

    let value = drive_caller(&dir, "root_dir_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "ok",
            "code:root_dir/0 and code:lib_dir/0 must return non-empty charlists"
        ),
        _ => panic!("expected ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3` loads a module from an in-memory binary.
///
/// The caller compiles a target module, reads its BEAM bytes, then calls
/// `code:load_binary/3` to load it. After the call, `code:is_loaded/1`
/// must return `{file, _}` (truthy) for that module.
#[test]
fn code_load_binary_loads_module_from_bytes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary");

    compile(
        &erlc,
        &dir,
        "lb_target",
        "-module(lb_target).\n\
         -export([ping/0]).\n\
         ping() -> pong.\n",
    );

    let target_bytes = std::fs::read(dir.join("lb_target.beam")).expect("read target .beam");
    let byte_list: String = target_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();

    let caller_src = format!(
        "-module(lb_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             {{module, lb_target}} = code:load_binary(lb_target, \"lb_target.beam\", Bytes),\n\
             {{file, _}} = code:is_loaded(lb_target),\n\
             loaded_ok.\n"
    );
    compile(&erlc, &dir, "lb_caller", &caller_src);

    let value = drive_caller(&dir, "lb_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "loaded_ok",
            "code:load_binary/3 must load the module and make is_loaded return {{file,_}}"
        ),
        _ => panic!("expected loaded_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3` with an *atom* `Filename` preserves the atom verbatim.
///
/// OTP's `loaded_filename()` type is `file:filename() | 'cover_compiled' |
/// 'preloaded'` (`lib/kernel/src/code_server.erl:55`). When the filename
/// argument is an atom (the `cover` tool loads instrumented modules via
/// `code:load_binary(Mod, cover_compiled, Bin)` -- `lib/tools/src/cover.erl`
/// `?TAG` = the atom `cover_compiled`), `code:which/1` and `code:is_loaded/1`
/// must report that *atom* unchanged, NOT a charlist string of its name.
///
/// `cover` relies on this exact round-trip: `get_compiled_still_loaded`
/// (`cover.erl`) filters on `code:which(Module) =:= cover_compiled`. If DREAM
/// coerces the atom to a string, every cover-compiled module is filtered out of
/// `cover:modules/0` and `cover:is_compiled/1` returns `false`, breaking the
/// whole tool. Differential-verified on OTP 29.0.5:
///   `code:which(M)` => `cover_compiled` (atom)
///   `code:is_loaded(M)` => `{file, cover_compiled}`
#[test]
fn code_load_binary_atom_filename_round_trips_verbatim() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("load-binary-atom");

    compile(
        &erlc,
        &dir,
        "lba_target",
        "-module(lba_target).\n\
         -export([ping/0]).\n\
         ping() -> pong.\n",
    );

    let target_bytes = std::fs::read(dir.join("lba_target.beam")).expect("read target .beam");
    let byte_list: String = target_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();

    // Load with the *atom* `cover_compiled` as the filename (exactly what the
    // `cover` tool does), then assert which/is_loaded report the atom verbatim.
    let caller_src = format!(
        "-module(lba_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bytes = <<{byte_list}>>,\n\
             {{module, lba_target}} =\n\
                 code:load_binary(lba_target, cover_compiled, Bytes),\n\
             cover_compiled = code:which(lba_target),\n\
             {{file, cover_compiled}} = code:is_loaded(lba_target),\n\
             atom_ok.\n"
    );
    compile(&erlc, &dir, "lba_caller", &caller_src);

    let value = drive_caller(&dir, "lba_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "atom_ok",
            "code:load_binary/3 with an atom filename must make which/is_loaded \
             report the atom verbatim (cover relies on this)"
        ),
        _ => panic!("expected atom_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:load_binary/3`, `code:soft_purge/1`, `erlang:check_old_code/1` lifecycle.
///
/// After `code:load_binary/3` installs a module:
///   1. `erlang:check_old_code/1` -> `false` (no old gen yet).
///   2. `code:load_binary/3` again to upgrade it (curr -> old).
///   3. `erlang:check_old_code/1` -> `true` (old gen present).
///   4. `code:soft_purge/1` -> `true` (no processes in old code).
///   5. `erlang:check_old_code/1` -> `false` (old gen cleared).
///
/// This exercises the two-version model round-trip from Erlang.
#[test]
fn code_delete_promotes_staged_etf_entry_soft_purge_does_not_and_empty_finish_flips() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("purge-lifecycle");

    // v1 of the target module.
    compile(
        &erlc,
        &dir,
        "purge_target",
        "-module(purge_target).\n\
         -export([version/0]).\n\
         version() -> v1.\n",
    );
    let v1_bytes = std::fs::read(dir.join("purge_target.beam")).expect("read v1");

    // v2 of the same module (same name, different export body).
    compile(
        &erlc,
        &dir,
        "purge_target",
        "-module(purge_target).\n\
         -export([version/0]).\n\
         version() -> v2.\n",
    );
    let v2_bytes = std::fs::read(dir.join("purge_target.beam")).expect("read v2");

    let v1_list: String = v1_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();
    let v2_list: String = v2_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();
    let purge_stub = export_ext_binary_literal("purge_lifecycle_stub", "soft_purge", 0);
    let failed_delete_stub = export_ext_binary_literal("purge_lifecycle_stub", "failed_delete", 0);
    let delete_stub = export_ext_binary_literal("purge_lifecycle_stub", "delete", 0);
    let finish_stub = export_ext_binary_literal("purge_lifecycle_stub", "finish_loading", 0);

    let caller_src = format!(
        "-module(purge_lifecycle_caller).\n\
         -export([run/0]).\n\
         safe(Bin) ->\n\
             try erlang:binary_to_term(Bin, [safe]) of\n\
                 _ -> true\n\
             catch error:badarg -> false\n\
             end.\n\
         run() ->\n\
             V1 = <<{v1_list}>>,\n\
             V2 = <<{v2_list}>>,\n\
             %% Load v1.\n\
             {{module, purge_target}} = code:load_binary(purge_target, \"purge_target.beam\", V1),\n\
             false = erlang:check_old_code(purge_target),\n\
             %% Load v2: v1 -> old, v2 -> curr.\n\
             {{module, purge_target}} = code:load_binary(purge_target, \"purge_target.beam\", V2),\n\
             true  = erlang:check_old_code(purge_target),\n\
             %% An occupied old generation rejects delete and aborts its flip.\n\
             FailedDeleteStub = {failed_delete_stub},\n\
             _ = erlang:binary_to_term(FailedDeleteStub),\n\
             false = safe(FailedDeleteStub),\n\
             false = code:delete(purge_target),\n\
             false = safe(FailedDeleteStub),\n\
             %% Trusted decode stages a stub. Soft purge performs no flip.\n\
             PurgeStub = {purge_stub},\n\
             _ = erlang:binary_to_term(PurgeStub),\n\
             false = safe(PurgeStub),\n\
             true  = code:soft_purge(purge_target),\n\
             false = safe(PurgeStub),\n\
             false = erlang:check_old_code(purge_target),\n\
             %% Successful delete owns an empty code-index flip.\n\
             DeleteStub = {delete_stub},\n\
             _ = erlang:binary_to_term(DeleteStub),\n\
             false = safe(DeleteStub),\n\
             true = code:delete(purge_target),\n\
             true = safe(FailedDeleteStub),\n\
             true = safe(PurgeStub),\n\
             true = safe(DeleteStub),\n\
             %% Even an empty finish_loading batch is a successful flip.\n\
             FinishStub = {finish_stub},\n\
             _ = erlang:binary_to_term(FinishStub),\n\
             false = safe(FinishStub),\n\
             ok = erlang:finish_loading([]),\n\
             true = safe(FinishStub),\n\
             lifecycle_ok.\n"
    );
    compile(&erlc, &dir, "purge_lifecycle_caller", &caller_src);

    let value = drive_caller(&dir, "purge_lifecycle_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "lifecycle_ok",
            "two-version lifecycle (load -> upgrade -> check_old -> soft_purge) must work"
        ),
        _ => panic!("expected lifecycle_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `code:atomic_load/1` commits a list of modules atomically.
///
/// Loads two independent modules as a batch. Both should be visible via
/// `code:is_loaded/1` after the call returns `ok`.
#[test]
fn code_atomic_load_success_promotes_staged_etf_entry_in_one_batch_flip() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-load");

    compile(
        &erlc,
        &dir,
        "al_mod_a",
        "-module(al_mod_a).\n\
         -export([hello/0]).\n\
         hello() -> a.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_mod_b",
        "-module(al_mod_b).\n\
         -export([hello/0]).\n\
         hello() -> b.\n",
    );

    let a_bytes = std::fs::read(dir.join("al_mod_a.beam")).expect("read al_mod_a");
    let b_bytes = std::fs::read(dir.join("al_mod_b.beam")).expect("read al_mod_b");

    let a_list: String = a_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();
    let b_list: String = b_bytes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if i == 0 {
                b.to_string()
            } else {
                format!(",{b}")
            }
        })
        .collect();
    let atomic_stub = export_ext_binary_literal("atomic_lifecycle_stub", "success", 0);

    let caller_src = format!(
        "-module(al_caller).\n\
         -export([run/0]).\n\
         safe(Bin) ->\n\
             try erlang:binary_to_term(Bin, [safe]) of\n\
                 _ -> true\n\
             catch error:badarg -> false\n\
             end.\n\
         run() ->\n\
             BA = <<{a_list}>>,\n\
             BB = <<{b_list}>>,\n\
             Stub = {atomic_stub},\n\
             _ = erlang:binary_to_term(Stub),\n\
             false = safe(Stub),\n\
             ok = code:atomic_load([{{al_mod_a, \"al_mod_a.beam\", BA}},\n\
                                     {{al_mod_b, \"al_mod_b.beam\", BB}}]),\n\
             true = safe(Stub),\n\
             {{file, _}} = code:is_loaded(al_mod_a),\n\
             {{file, _}} = code:is_loaded(al_mod_b),\n\
             a = al_mod_a:hello(),\n\
             b = al_mod_b:hello(),\n\
             atomic_ok.\n"
    );
    compile(&erlc, &dir, "al_caller", &caller_src);

    let value = drive_caller(&dir, "al_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "atomic_ok",
            "code:atomic_load/1 must commit all modules and make them is_loaded"
        ),
        _ => panic!("expected atomic_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// OTP's atomic-load filename guard accepts arbitrary cons elements and tails.
#[test]
fn code_atomic_load_preserves_arbitrary_advisory_filename_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-advisory-filename");
    compile(
        &erlc,
        &dir,
        "al_advisory_target",
        "-module(al_advisory_target).\n-export([value/0]).\nvalue() -> advisory_value.\n",
    );
    let bytes =
        std::fs::read(dir.join("al_advisory_target.beam")).expect("read advisory target bytecode");
    let byte_list = beam_binary_literal(&bytes);
    let source = format!(
        "-module(al_advisory_caller).\n\
         -export([run/0]).\n\
         available([{{\"al_advisory_target\", File, true}} | _]) -> File;\n\
         available([_ | Rest]) -> available(Rest);\n\
         available([]) -> missing.\n\
         run() ->\n\
             Ref = make_ref(),\n\
             Shared = {{shared, Ref, [7]}},\n\
             File = [{{tuple, Shared}}, #{{key => Shared}}, <<1,2>>, self(), Ref, Shared, Shared | Ref],\n\
             ok = code:atomic_load([{{al_advisory_target, File, <<{byte_list}>>}}]),\n\
             File = code:which(al_advisory_target),\n\
             File = available(code:all_available()),\n\
             advisory_value = al_advisory_target:value(),\n\
             advisory_ok.\n"
    );
    compile(&erlc, &dir, "al_advisory_caller", &source);
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the fixture compiler and oracle use the pinned OTP");
    let erl = otp.executable("erl").expect("pinned erl");
    let output = Command::new("timeout")
        .arg("10s")
        .arg(erl)
        .args(["-noshell", "-pa"])
        .arg(&dir)
        .args([
            "-eval",
            "io:format(\"~p~n\", [al_advisory_caller:run()]), halt().",
        ])
        .output()
        .expect("run pinned advisory filename oracle");
    assert!(
        output.status.success(),
        "pinned OTP advisory filename failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "advisory_ok"
    );
    assert_eq!(
        drive_caller(&dir, "al_advisory_caller"),
        Term::Atom(erly_symbols::Atom::known("advisory_ok")),
        "atomic load preserves arbitrary list elements and local identities through both readers"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A failing entry poisons the whole batch: the good module must NOT be
/// committed. Real OTP 29: `code:atomic_load([good, {bad, F, <<"garbage">>}])`
/// returns `{error,[{bad,badfile}]}` (only the failing entry listed) and
/// `code:is_loaded(good)` stays `false`.
#[test]
fn code_atomic_load_partial_failure_does_not_promote_staged_etf_entry() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-partial");

    compile(
        &erlc,
        &dir,
        "al_pf_good",
        "-module(al_pf_good).\n\
         -export([hello/0]).\n\
         hello() -> good.\n",
    );

    // The good module loads by atom from the code path (`dir` is on it);
    // the bad entry supplies a binary that is not a BEAM file.
    let atomic_failure_stub = export_ext_binary_literal("atomic_lifecycle_stub", "failed_batch", 0);
    let caller_src = "-module(al_pf_caller).\n\
         -export([run/0]).\n\
         safe(Bin) ->\n\
             try erlang:binary_to_term(Bin, [safe]) of\n\
                 _ -> true\n\
             catch error:badarg -> false\n\
             end.\n\
         run() ->\n\
             Stub = __ATOMIC_FAILURE_STUB__,\n\
             _ = erlang:binary_to_term(Stub),\n\
             false = safe(Stub),\n\
             Garbage = <<\"this is not a beam file\">>,\n\
             {error, [{al_pf_bad, badfile}]} =\n\
                 code:atomic_load([al_pf_good, {al_pf_bad, \"x.beam\", Garbage}]),\n\
             false = safe(Stub),\n\
             false = code:is_loaded(al_pf_good),\n\
             partial_ok.\n"
        .replace("__ATOMIC_FAILURE_STUB__", &atomic_failure_stub);
    compile(&erlc, &dir, "al_pf_caller", &caller_src);

    let value = drive_caller(&dir, "al_pf_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "partial_ok",
            "a failing entry must poison the batch; nothing committed"
        ),
        _ => panic!("expected partial_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module listed twice is rejected. Real OTP 29:
/// `code:atomic_load([m, m])` returns `{error,[{m,duplicated}]}` (one
/// entry, not two) and loads nothing.
#[test]
fn code_atomic_load_rejects_duplicated_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup");

    compile(
        &erlc,
        &dir,
        "al_dup_mod",
        "-module(al_dup_mod).\n\
         -export([hello/0]).\n\
         hello() -> dup.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_dup_caller",
        "-module(al_dup_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_dup_mod, duplicated}]} =\n\
                 code:atomic_load([al_dup_mod, al_dup_mod]),\n\
             false = code:is_loaded(al_dup_mod),\n\
             dup_ok.\n",
    );

    let value = drive_caller(&dir, "al_dup_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "dup_ok",
            "a duplicated module must reject the batch with reason `duplicated`"
        ),
        _ => panic!("expected dup_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module that still has old code rejects the batch with `not_purged`,
/// and the sibling good entry is NOT committed. Real OTP 29 (probed via
/// load v1 -> load v2 -> atomic_load v3): `{error,[{m,not_purged}]}` and
/// the sibling stays unloaded.
#[test]
fn code_atomic_load_rejects_not_purged_and_commits_nothing() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-notpurged");

    // Three versions of the same module, compiled from per-version subdirs
    // (erlc requires module name == file name).
    for (ver, body) in [("v1", "one"), ("v2", "two"), ("v3", "three")] {
        let subdir = dir.join(ver);
        std::fs::create_dir_all(&subdir).expect("mkdir version dir");
        compile(
            &erlc,
            &subdir,
            "al_np_mod",
            &format!(
                "-module(al_np_mod).\n\
                 -export([hello/0]).\n\
                 hello() -> {body}.\n"
            ),
        );
    }
    compile(
        &erlc,
        &dir,
        "al_np_good",
        "-module(al_np_good).\n\
         -export([hello/0]).\n\
         hello() -> good.\n",
    );

    let read_version = |ver: &str| -> String {
        let bytes = std::fs::read(dir.join(ver).join("al_np_mod.beam")).expect("read version");
        bytes
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if i == 0 {
                    b.to_string()
                } else {
                    format!(",{b}")
                }
            })
            .collect()
    };
    let v1 = read_version("v1");
    let v2 = read_version("v2");
    let v3 = read_version("v3");

    let caller_src = format!(
        "-module(al_np_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             B1 = <<{v1}>>,\n\
             B2 = <<{v2}>>,\n\
             B3 = <<{v3}>>,\n\
             {{module, al_np_mod}} = code:load_binary(al_np_mod, \"al_np_mod.beam\", B1),\n\
             {{module, al_np_mod}} = code:load_binary(al_np_mod, \"al_np_mod.beam\", B2),\n\
             {{error, [{{al_np_mod, not_purged}}]}} =\n\
                 code:atomic_load([{{al_np_mod, \"al_np_mod.beam\", B3}}, al_np_good]),\n\
             false = code:is_loaded(al_np_good),\n\
             np_ok.\n"
    );
    compile(&erlc, &dir, "al_np_caller", &caller_src);

    let value = drive_caller(&dir, "al_np_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "np_ok",
            "old code must reject the batch with `not_purged`, committing nothing"
        ),
        _ => panic!("expected np_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A module with an `-on_load` function is rejected. Real OTP 29:
/// `{error,[{m,on_load_not_allowed}]}`.
#[test]
fn code_atomic_load_rejects_on_load_module() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-onload");

    compile(
        &erlc,
        &dir,
        "al_onload_mod",
        "-module(al_onload_mod).\n\
         -export([hello/0]).\n\
         -on_load(init/0).\n\
         init() -> ok.\n\
         hello() -> onload.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_onload_caller",
        "-module(al_onload_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_onload_mod, on_load_not_allowed}]} =\n\
                 code:atomic_load([al_onload_mod]),\n\
             false = code:is_loaded(al_onload_mod),\n\
             onload_ok.\n",
    );

    let value = drive_caller(&dir, "al_onload_caller");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "onload_ok",
            "an -on_load module must reject the batch with `on_load_not_allowed`"
        ),
        _ => panic!("expected onload_ok, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The error families are short-circuiting stages, and `duplicated`
/// (stage 1, checked over the raw input names BEFORE any loading) wins
/// over `badfile` (stage 2). Real OTP 29:
/// `[good, good, {bad, F, <<"garbage">>}]` -> `{error,[{good,duplicated}]}`
/// -- the badfile entry is not reported, and nothing is loaded.
#[test]
fn code_atomic_load_duplicated_wins_over_badfile() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup-vs-badfile");

    compile(
        &erlc,
        &dir,
        "al_dvb_mod",
        "-module(al_dvb_mod).\n\
         -export([hello/0]).\n\
         hello() -> dvb.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_dvb_caller",
        "-module(al_dvb_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_dvb_mod, duplicated}]} =\n\
                 code:atomic_load([al_dvb_mod, al_dvb_mod,\n\
                                   {al_dvb_bad, \"x.beam\", Garbage}]),\n\
             false = code:is_loaded(al_dvb_mod),\n\
             dvb_ok.\n",
    );

    let value = drive_caller(&dir, "al_dvb_caller");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "dvb_ok"),
        _ => panic!("expected dvb_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `duplicated` is detected before file resolution: a module that does
/// not even exist on the code path still reports `duplicated`, not
/// `nofile`. Real OTP 29: `[missing, missing]` ->
/// `{error,[{missing,duplicated}]}`.
#[test]
fn code_atomic_load_duplicated_wins_over_nofile() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-dup-missing");

    compile(
        &erlc,
        &dir,
        "al_dm_caller",
        "-module(al_dm_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_no_such_mod, duplicated}]} =\n\
                 code:atomic_load([al_no_such_mod, al_no_such_mod]),\n\
             dm_ok.\n",
    );

    let value = drive_caller(&dir, "al_dm_caller");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "dm_ok"),
        _ => panic!("expected dm_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// n occurrences of a module yield n-1 `duplicated` entries. Real
/// OTP 29: `[m, m, m]` -> `{error,[{m,duplicated},{m,duplicated}]}`.
#[test]
fn code_atomic_load_triple_duplicate_yields_two_entries() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-triple-dup");

    compile(
        &erlc,
        &dir,
        "al_td_caller",
        "-module(al_td_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {error, [{al_td_mod, duplicated}, {al_td_mod, duplicated}]} =\n\
                 code:atomic_load([al_td_mod, al_td_mod, al_td_mod]),\n\
             td_ok.\n",
    );

    let value = drive_caller(&dir, "al_td_caller");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "td_ok"),
        _ => panic!("expected td_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `badfile` (stage 2) suppresses `on_load_not_allowed` (stage 3). Real
/// OTP 29: `[onload_mod, {bad, F, <<"garbage">>}]` ->
/// `{error,[{bad,badfile}]}` only.
#[test]
fn code_atomic_load_badfile_wins_over_on_load() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-badfile-vs-onload");

    compile(
        &erlc,
        &dir,
        "al_bvo_onload",
        "-module(al_bvo_onload).\n\
         -export([hello/0]).\n\
         -on_load(init/0).\n\
         init() -> ok.\n\
         hello() -> onload.\n",
    );
    compile(
        &erlc,
        &dir,
        "al_bvo_caller",
        "-module(al_bvo_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_bvo_bad, badfile}]} =\n\
                 code:atomic_load([al_bvo_onload,\n\
                                   {al_bvo_bad, \"x.beam\", Garbage}]),\n\
             bvo_ok.\n",
    );

    let value = drive_caller(&dir, "al_bvo_caller");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "bvo_ok"),
        _ => panic!("expected bvo_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Binary-form errors precede atom-form errors regardless of input
/// order (OTP's `load_bins` runs before `load_mods`; `Error0 ++
/// Error1`). Real OTP 29: `[missing, {bad, F, G}]` ->
/// `{error,[{bad,badfile},{missing,nofile}]}`.
#[test]
fn code_atomic_load_binary_form_errors_precede_atom_form() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-err-order");

    compile(
        &erlc,
        &dir,
        "al_eo_caller",
        "-module(al_eo_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Garbage = <<\"not a beam\">>,\n\
             {error, [{al_eo_bad, badfile}, {al_eo_missing, nofile}]} =\n\
                 code:atomic_load([al_eo_missing,\n\
                                   {al_eo_bad, \"x.beam\", Garbage}]),\n\
             eo_ok.\n",
    );

    let value = drive_caller(&dir, "al_eo_caller");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "eo_ok"),
        _ => panic!("expected eo_ok, got {value:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A malformed ELEMENT (not just a non-list argument) raises
/// function_clause: `partition_load/3` checks every entry's shape
/// before any other family. Real OTP 29: a tuple with a non-atom
/// module, or a binary (non-list) filename, both raise.
#[test]
fn code_atomic_load_malformed_element_raises_function_clause() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-bad-element");

    compile(
        &erlc,
        &dir,
        "al_be_caller",
        "-module(al_be_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Bin = <<\"x\">>,\n\
             A = try code:atomic_load([{1, \"f.beam\", Bin}]) of\n\
                     R1 -> {unexpected, R1}\n\
                 catch error:function_clause:Stack1 -> [Frame1|_] = Stack1, {fc1, Frame1}\n\
                 end,\n\
             B = try code:atomic_load([{al_be_m, <<\"f.beam\">>, Bin}]) of\n\
                     R2 -> {unexpected, R2}\n\
                 catch error:function_clause:Stack2 -> [Frame2|_] = Stack2, {fc2, Frame2}\n\
                 end,\n\
             {A, B}.\n",
    );

    let expected = pinned_caller_result(&dir, "al_be_caller");
    let value = drive_caller(&dir, "al_be_caller");
    assert_eq!(
        value, expected,
        "malformed atomic inputs preserve the full first error frame"
    );
    let fields = tuple(&value).expect("two malformed-input outcomes");
    assert_eq!(fields.len(), 2);
    for (outcome, expected_tag) in fields.iter().zip(["fc1", "fc2"]) {
        let fields = tuple(outcome).expect("caught error and full first frame");
        assert!(matches!(&fields[0], Term::Atom(tag) if tag.as_str() == expected_tag));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A non-list argument raises `error:function_clause` (OTP:
/// `atomic_load/1`'s `badarg` arm calls `error(function_clause, [Modules])`)
/// -- it does NOT return an `{error, ...}` tuple.
#[test]
fn code_atomic_load_non_list_raises_function_clause() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("atomic-nonlist");

    compile(
        &erlc,
        &dir,
        "al_nonlist_caller",
        "-module(al_nonlist_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             try code:atomic_load(not_a_list) of\n\
                 R -> {unexpected_return, R}\n\
             catch\n\
                 error:function_clause:Stack -> [Frame|_] = Stack, {fc_ok, Frame}\n\
             end.\n",
    );

    let expected = pinned_caller_result(&dir, "al_nonlist_caller");
    let value = drive_caller(&dir, "al_nonlist_caller");
    assert_eq!(
        value, expected,
        "non-list atomic input preserves the full partition error frame"
    );
    let fields = tuple(&value).expect("caught function_clause and full first frame");
    assert!(
        matches!(&fields[0], Term::Atom(tag) if tag.as_str() == "fc_ok"),
        "a non-list argument raises function_clause rather than returning an error tuple"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A cold filesystem load parks only its caller. The ticker is ordinary BEAM
/// code, so this proves the scheduler keeps running another process while the
/// code-service worker waits for bytes from the filesystem.
#[cfg(unix)]
#[test]
fn cold_load_abs_does_not_block_other_beam_processes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("cold-load-progress");
    compile(
        &erlc,
        &dir,
        "cold_load_target",
        "-module(cold_load_target).\n-export([value/0]).\nvalue() -> ok.\n",
    );
    let target_path = dir.join("cold_load_target.beam");
    let target_bytes = std::fs::read(&target_path).expect("read target beam");
    std::fs::remove_file(&target_path).expect("remove target beam");
    let status = Command::new("mkfifo")
        .arg(&target_path)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed");

    let base = dir.join("cold_load_target");
    compile(
        &erlc,
        &dir,
        "cold_load_caller",
        &format!(
            "-module(cold_load_caller).\n\
             -export([run/0]).\n\
             run() ->\n\
                 Parent = self(),\n\
                 Ticker = spawn(fun() -> ticker(Parent, 0) end),\n\
                 Ticker ! go,\n\
                 Result = code:load_abs(\"{}\"),\n\
                 Ticker ! stop,\n\
                 receive {{ticks, Count}} -> {{Result, Count}} end.\n\
             ticker(Parent, Count) ->\n\
                 receive\n\
                     go -> ticker(Parent, Count);\n\
                     stop -> Parent ! {{ticks, Count}}\n\
                 after 0 ->\n\
                     ticker(Parent, Count + 1)\n\
                 end.\n",
            base.display()
        ),
    );

    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        use std::io::Write;
        let mut fifo = std::fs::OpenOptions::new()
            .write(true)
            .open(target_path)
            .expect("open target fifo");
        fifo.write_all(&target_bytes).expect("write target beam");
    });
    let value = drive_caller(&dir, "cold_load_caller");
    writer.join().expect("writer thread");

    let Term::Tuple(result) = &value else {
        panic!("expected load result and ticker count, got {value:?}");
    };
    assert_eq!(result.len(), 2);
    assert!(
        matches!(&result[0], Term::Tuple(load) if load.len() == 2
            && matches!(&load[0], Term::Atom(a) if a.as_str() == "module")
            && matches!(&load[1], Term::Atom(a) if a.as_str() == "cold_load_target")),
        "cold load failed: {value:?}"
    );
    assert!(
        integer(&result[1]).is_some_and(|count| count > 0),
        "ticker made no progress while filesystem load waited: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Killing a caller while its cold load is in flight cancels publication,
/// releases the serialized lane, and leaves a later load able to succeed.
#[cfg(all(unix, feature = "test-observability"))]
#[test]
fn cancelling_cold_load_rolls_back_and_releases_code_lane() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("cold-load-cancel");
    compile(
        &erlc,
        &dir,
        "cancel_load_target",
        "-module(cancel_load_target).\n-export([value/0]).\nvalue() -> ok.\n",
    );
    let target_path = dir.join("cancel_load_target.beam");
    let target_bytes = std::fs::read(&target_path).expect("read target beam");
    std::fs::remove_file(&target_path).expect("remove target beam");
    let status = Command::new("mkfifo")
        .arg(&target_path)
        .status()
        .expect("spawn mkfifo");
    assert!(status.success(), "mkfifo failed");

    let base = dir.join("cancel_load_target");
    compile(
        &erlc,
        &dir,
        "cancel_load_caller",
        &format!(
            "-module(cancel_load_caller).\n\
             -export([run/0]).\n\
             run() ->\n\
                 Parent = self(),\n\
                 Loader = spawn(fun() ->\n\
                     Parent ! {{started, self()}},\n\
                     Result = code:load_abs(\"{}\"),\n\
                     Parent ! {{unexpected_result, Result}}\n\
                 end),\n\
                 receive load_admitted -> exit(Loader, kill) end,\n\
                 receive {{unexpected_result, Result}} -> {{unexpected, Result}}\n\
                 after 250 ->\n\
                     {{code:is_loaded(cancel_load_target),\n\
                       code:load_abs(\"{}\")}}\n\
                 end.\n",
            base.display(),
            base.display()
        ),
    );

    let replacement_path = target_path.clone();
    let replacement_bytes = target_bytes.clone();
    let (admitted_tx, admitted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        {
            use std::io::Write;
            let mut fifo = std::fs::OpenOptions::new()
                .write(true)
                .open(&replacement_path)
                .expect("open target fifo");
            // Opening this exact FIFO requires the original load reader.
            // Hold its bytes until the actual loader terminal is observed.
            admitted_tx
                .send(())
                .expect("report the admitted FIFO reader");
            release_rx
                .recv()
                .expect("the original loader cancellation releases the writer");
            fifo.write_all(&replacement_bytes)
                .expect("write target beam");
        }
        std::fs::remove_file(&replacement_path).expect("remove target fifo");
        std::fs::write(&replacement_path, replacement_bytes).expect("restore target beam");
    });

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    activate_code_wrappers(&mut sched);
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes = std::fs::read(dir.join("cancel_load_caller.beam")).expect("read caller");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate caller");
    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut admitted = false;
    let mut reader_admitted = false;
    let mut loader = None;
    let mut release = Some(release_tx);
    let mut value = None;
    for _ in 0..4_000 {
        if loader.is_none()
            && let Some(message) = sched
                .test_take_mailbox_message(&entry)
                .expect("take the original started handshake")
        {
            let handshake = owned_to_etf(message).expect("project started handshake");
            let Term::Tuple(fields) = &handshake else {
                panic!("the original loader publishes its identity tuple");
            };
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0], Term::Atom(erly_symbols::Atom::known("started")));
            let Term::Pid(wire_loader) = &fields[1] else {
                panic!("the original started handshake retains the loader PID");
            };
            loader = Some(
                sched
                    .test_resident_pids()
                    .into_iter()
                    .find(|pid| pid.to_erly() == *wire_loader)
                    .expect("the exact original loader is still resident before cancellation"),
            );
        }
        reader_admitted |= admitted_rx.try_recv().is_ok();
        if !admitted && reader_admitted && loader.is_some() {
            admitted = true;
            assert!(
                sched.test_deliver_owned_message(
                    &entry,
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                        "load_admitted"
                    ))
                ),
                "the original supervisor receives the load-admission handshake"
            );
        }
        match sched.run_one() {
            RunResult::Exited(pid, _, result) if pid == entry => {
                value = Some(owned_to_etf(result).expect("decode original caller result"));
                break;
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("cancellation supervisor raised: {error:?}");
            }
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
        if admitted
            && loader
                .as_ref()
                .is_some_and(|pid| !sched.test_contains_resident(pid))
            && let Some(release) = release.take()
        {
            release
                .send(())
                .expect("release original reader after exact loader removal");
        }
    }
    assert!(admitted, "the original FIFO load must be admitted");
    assert!(
        release.is_none(),
        "the original loader terminal must precede byte release"
    );
    let value = value.expect("the original cancellation observation returns within 4000 slots");
    writer.join().expect("writer thread");
    let Term::Tuple(result) = &value else {
        panic!("expected cancellation observation and later load, got {value:?}");
    };
    assert_eq!(result.len(), 2);
    assert!(
        matches!(&result[0], Term::Atom(a) if a.as_str() == "false"),
        "cancelled generation became visible: {value:?}"
    );
    assert!(
        matches!(&result[1], Term::Tuple(load) if load.len() == 2
            && matches!(&load[0], Term::Atom(a) if a.as_str() == "module")
            && matches!(&load[1], Term::Atom(a) if a.as_str() == "cancel_load_target")),
        "code lane did not accept the later load: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_load_file_runs_on_load_before_publication() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("explicit-on-load-ok");
    compile(
        &erlc,
        &dir,
        "explicit_on_load_ok",
        "-module(explicit_on_load_ok).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() -> persistent_term:put({explicit_on_load_ok, hook}, ran), ok.\n\
         value() -> ok.\n",
    );
    compile(
        &erlc,
        &dir,
        "explicit_on_load_ok_caller",
        "-module(explicit_on_load_ok_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Load = code:load_file(explicit_on_load_ok),\n\
             {Load, persistent_term:get({explicit_on_load_ok, hook}, missing)}.\n",
    );
    let value = drive_caller(&dir, "explicit_on_load_ok_caller");
    assert!(
        matches!(&value, Term::Tuple(result) if result.len() == 2
            && matches!(&result[0], Term::Tuple(load) if load.len() == 2
                && matches!(&load[0], Term::Atom(a) if a.as_str() == "module"))
            && matches!(&result[1], Term::Atom(a) if a.as_str() == "ran")),
        "load returned before its on_load hook completed: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_on_load_runner_stays_with_its_owning_scheduler() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("explicit-on-load-pinned");
    compile(
        &erlc,
        &dir,
        "explicit_on_load_spin",
        "-module(explicit_on_load_spin).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() -> spin().\n\
         spin() -> spin().\n\
         value() -> ok.\n",
    );
    compile(
        &erlc,
        &dir,
        "explicit_on_load_spin_caller",
        "-module(explicit_on_load_spin_caller).\n\
         -export([run/0]).\n\
         run() -> code:load_file(explicit_on_load_spin).\n",
    );

    let mut primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    primary.code_path_mut().add_pathz(dir.clone());
    let bytes =
        std::fs::read(dir.join("explicit_on_load_spin_caller.beam")).expect("read caller beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller beam");
    let caller_module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller beam");
    let caller_module = primary
        .activate_portable_module(Arc::new(caller_module))
        .expect("activate exact caller owner");

    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let run = schedulers[0]
        .atom_table()
        .intern("run")
        .expect("intern run");
    let caller = schedulers[0].spawn_activated_module(
        caller_module,
        EntryPoint {
            function: run,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let identity_domain = schedulers[0].vm_identity_domain().clone();
    let initial: HashSet<(u32, u32)> = schedulers[0]
        .test_resident_pids()
        .into_iter()
        .map(|pid| {
            pid.local_parts(&identity_domain)
                .expect("an initial process belongs to this VM")
        })
        .collect();

    for _ in 0..100 {
        if matches!(schedulers[0].run_one(), RunResult::Waiting(pid) if pid == caller) {
            break;
        }
    }

    let mut runner = None;
    for _ in 0..4_000 {
        // Let the idle sibling probe first. It must neither claim the caller's
        // queued code operation nor steal the scheduler-local hook runner.
        let _ = schedulers[1].run_one();
        let _ = schedulers[0].run_one();
        runner = schedulers[0].test_resident_pids().into_iter().find(|pid| {
            pid.local_parts(&identity_domain)
                .is_some_and(|key| !initial.contains(&key))
        });
        if runner.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let runner = runner.expect("explicit code operation did not start its on_load runner");
    assert!(
        schedulers[0].test_contains_resident(&runner),
        "runner belongs to the operation-owning scheduler"
    );

    for _ in 0..256 {
        let _ = schedulers[1].run_one();
        let _ = schedulers[0].run_one();
    }
    assert!(
        schedulers[0].test_contains_resident(&runner)
            && !schedulers[1].test_contains_resident(&runner),
        "the hook runner left its fixed transaction-owning scheduler"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explicit_load_file_rolls_back_failed_on_load() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("explicit-on-load-fail");
    compile(
        &erlc,
        &dir,
        "explicit_on_load_fail",
        "-module(explicit_on_load_fail).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() -> not_ok.\n\
         value() -> ok.\n",
    );
    compile(
        &erlc,
        &dir,
        "explicit_on_load_fail_caller",
        "-module(explicit_on_load_fail_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {code:load_file(explicit_on_load_fail),\n\
              code:is_loaded(explicit_on_load_fail)}.\n",
    );
    let value = drive_caller(&dir, "explicit_on_load_fail_caller");
    assert!(
        matches!(&value, Term::Tuple(result) if result.len() == 2
            && matches!(&result[0], Term::Tuple(load) if load.len() == 2
                && matches!(&load[0], Term::Atom(a) if a.as_str() == "error")
                && matches!(&load[1], Term::Atom(a) if a.as_str() == "on_load_failure"))
            && matches!(&result[1], Term::Atom(a) if a.as_str() == "false")),
        "failed on_load candidate was not rolled back: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn code_query_work_is_charged_to_the_calling_process() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("query-reductions");
    compile(
        &erlc,
        &dir,
        "query_reductions_caller",
        "-module(query_reductions_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             {reductions, Before} = process_info(self(), reductions),\n\
             _ = code:all_available(),\n\
             {reductions, After} = process_info(self(), reductions),\n\
             After - Before.\n",
    );
    for index in 0..64 {
        std::fs::write(dir.join(format!("query_entry_{index}.beam")), b"not parsed")
            .expect("write directory entry");
    }
    let value = drive_caller(&dir, "query_reductions_caller");
    assert!(
        integer(&value).is_some_and(|reductions| reductions >= 64),
        "whole-path query work was not charged to its caller: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ensure_modules_loaded_runs_each_on_load_candidate_in_sequence() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("ensure-many-on-load");
    for (name, marker) in [("ensure_hook_a", "a"), ("ensure_hook_b", "b")] {
        compile(
            &erlc,
            &dir,
            name,
            &format!(
                "-module({name}).\n\
                 -on_load(init/0).\n\
                 -export([value/0]).\n\
                 init() -> persistent_term:put({{{name}, hook}}, {marker}), ok.\n\
                 value() -> ok.\n"
            ),
        );
    }
    compile(
        &erlc,
        &dir,
        "ensure_many_hooks_caller",
        "-module(ensure_many_hooks_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             Result = code:ensure_modules_loaded([ensure_hook_a, ensure_hook_b]),\n\
             {Result,\n\
              persistent_term:get({ensure_hook_a, hook}, missing),\n\
              persistent_term:get({ensure_hook_b, hook}, missing)}.\n",
    );
    let value = drive_caller(&dir, "ensure_many_hooks_caller");
    assert!(
        matches!(&value, Term::Tuple(result) if result.len() == 3
            && matches!(&result[0], Term::Atom(a) if a.as_str() == "ok")
            && matches!(&result[1], Term::Atom(a) if a.as_str() == "a")
            && matches!(&result[2], Term::Atom(a) if a.as_str() == "b")),
        "ensure_modules_loaded did not finish every on_load candidate: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_code_service_ensure_many_ghost_only_does_not_flip_etf_entries() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("ensure-many-ghost-etf");
    let stub = export_ext_binary_literal("ensure_many_ghost_etf_stub", "missing", 0);
    compile(
        &erlc,
        &dir,
        "ensure_many_ghost_etf_caller",
        &format!(
            "-module(ensure_many_ghost_etf_caller).\n\
             -export([run/0]).\n\
             safe(Bin) ->\n\
                 try erlang:binary_to_term(Bin, [safe]) of\n\
                     _ -> true\n\
                 catch\n\
                     error:badarg -> false\n\
                 end.\n\
             run() ->\n\
                 Stub = {stub},\n\
                 _ = erlang:binary_to_term(Stub),\n\
                 false = safe(Stub),\n\
                 {{error, [{{ensure_many_ghost_etf_missing, nofile}}]}} =\n\
                     code:ensure_modules_loaded([ensure_many_ghost_etf_missing]),\n\
                 false = safe(Stub),\n\
                 ghost_only_stays_staged.\n"
        ),
    );
    let value = drive_caller(&dir, "ensure_many_ghost_etf_caller");
    assert!(
        matches!(&value, Term::Atom(atom)
            if atom.as_str() == "ghost_only_stays_staged"),
        "ghost-only ensure_modules_loaded promoted staged ETF entries: {value:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An on_load hook is ordinary BEAM execution, not exclusive lane occupancy.
/// Its distinct dependency must publish before the outer candidate does.
#[test]
fn on_load_can_load_a_distinct_module_before_outer_publication() {
    let erlc = erlc_path().expect("pinned OTP compiler");
    let dir = unique_tmpdir("nested-on-load-progress");
    compile(
        &erlc,
        &dir,
        "nested_on_load_dependency",
        "-module(nested_on_load_dependency).\n\
         -export([value/0]).\n\
         value() -> dependency_ready.\n",
    );
    compile(
        &erlc,
        &dir,
        "nested_on_load_outer",
        "-module(nested_on_load_outer).\n\
         -on_load(init/0).\n\
         -export([value/0]).\n\
         init() ->\n\
             {Controller, File, Binary} = persistent_term:get(nested_on_load_input),\n\
             Owner = self(),\n\
             put(hook_owner, Owner),\n\
             Controller ! {hook_started, Owner},\n\
             {module, nested_on_load_dependency} =\n\
                 code:load_binary(nested_on_load_dependency, File, Binary),\n\
             dependency_ready = nested_on_load_dependency:value(),\n\
             true = erts_internal:garbage_collect(major),\n\
             Owner = get(hook_owner),\n\
             Controller ! {nested_loaded, Owner},\n\
             receive release_hook -> ok end.\n\
         value() -> outer_ready.\n",
    );
    compile(
        &erlc,
        &dir,
        "nested_on_load_caller",
        "-module(nested_on_load_caller).\n\
         -export([run/0]).\n\
         run() ->\n\
             true = load(normal),\n\
             true = code:delete(nested_on_load_outer),\n\
             true = code:soft_purge(nested_on_load_outer),\n\
             load(cancel).\n\
         load(Mode) ->\n\
             Parent = self(),\n\
             {nested_on_load_dependency, Binary, File} =\n\
                 code:get_object_code(nested_on_load_dependency),\n\
             persistent_term:put(nested_on_load_input, {Parent, File, Binary}),\n\
             {Loader, Monitor} = spawn_monitor(fun() ->\n\
                 Parent ! {outer_loaded, code:load_file(nested_on_load_outer)} end),\n\
             Hook = receive {hook_started, HookPid} -> HookPid end,\n\
             try\n\
                 receive\n\
                     {nested_loaded, Hook} ->\n\
                         false = erlang:module_loaded(nested_on_load_outer),\n\
                         true = erlang:module_loaded(nested_on_load_dependency),\n\
                         case Mode of\n\
                             normal ->\n\
                                 Hook ! release_hook,\n\
                                 receive {outer_loaded, {module, nested_on_load_outer}} -> ok\n\
                                 after 2000 -> error(outer_publication_stalled) end,\n\
                                 receive {'DOWN', Monitor, process, Loader, normal} -> ok end;\n\
                             cancel ->\n\
                                 exit(Loader, kill),\n\
                                 receive {'DOWN', Monitor, process, Loader, killed} -> ok end,\n\
                                 Hook ! release_hook,\n\
                                 true = await_publication(2000)\n\
                         end,\n\
                         outer_ready = nested_on_load_outer:value(),\n\
                         true\n\
                 after 2000 -> nested_load_stalled end\n\
             after\n\
                 Hook ! release_hook,\n\
                 persistent_term:erase(nested_on_load_input)\n\
             end.\n\
         await_publication(0) -> error(cancelled_client_lost_publication);\n\
         await_publication(Remaining) ->\n\
             case erlang:module_loaded(nested_on_load_outer) of\n\
                 true -> true;\n\
                 false -> receive after 1 -> await_publication(Remaining - 1) end\n\
             end.\n",
    );
    let expected = pinned_caller_result(&dir, "nested_on_load_caller");
    assert!(matches!(&expected, Term::Atom(atom) if atom.as_str() == "true"));
    let actual = drive_caller(&dir, "nested_on_load_caller");
    assert_eq!(
        actual, expected,
        "nested load must advance before outer publication"
    );
    let _ = std::fs::remove_dir_all(dir);
}
