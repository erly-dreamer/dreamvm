//! Pinned-OTP differential for local-fun generation identity, reload, purge
//! and the stale-fun edges.
//!
//! This is the code-lifetime control for the process contract
//! in `docs/reference/rust-sdk/process-homes.md` (same-pid Rust/BEAM convergence, ADR 0045). A local fun retains
//! logical `ErlFunEntry` identity while dormant and acquires the selected
//! callable-generation lease at invocation, while an external `fun M:F/A`
//! resolves the latest exported generation. Those rules are meaningful only
//! against real pinned-OTP behaviour, which this test establishes.
//!
//! It runs through the CLI rather than the in-process `Vm` because the probe
//! needs a real `code` server (`code:load_binary/3`, `soft_purge/1`,
//! `purge/1`, `delete/1`), which is OTP bytecode rather than a DREAM BIF.
//!
//! Both generations declare `-module(convergence_fun_gen)` but are committed
//! as `convergence_fun_gen_v1.beam` / `convergence_fun_gen_v2.beam`, so there
//! is no `convergence_fun_gen.beam` for either VM to autoload. Every
//! generation transition in the probe is an explicit `code:load_binary/3`.

use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures")
}

fn probe_eval(entry: &str, fixtures: &Path) -> String {
    format!(
        "convergence_fun_lifecycle:{entry}(\"{dir}/convergence_fun_gen_v1.beam\", \
         \"{dir}/convergence_fun_gen_v2.beam\"), halt().",
        dir = fixtures.display()
    )
}

struct Transcript {
    rows: Vec<String>,
    stderr: String,
    status: Option<i32>,
}

fn run_otp(otp_root: &Path, entry: &str) -> Transcript {
    eval_otp(otp_root, &probe_eval(entry, &fixtures_dir()))
}

fn eval_otp(otp_root: &Path, expression: &str) -> Transcript {
    let fixtures = fixtures_dir();
    // Run from a scratch directory: an aborting VM writes its crashdump into
    // the working directory, and the purge probe below deliberately aborts
    // DREAM. Without this the test would drop `erl_crash.dump` files into the
    // crate root on every run, and one of those names is a committed fixture.
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    let output = Command::new(tool_bin(otp_root, "erl"))
        .current_dir(scratch.path())
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(&fixtures)
        .arg("-eval")
        .arg(expression)
        .output()
        .expect("run pinned OTP fun-lifecycle probe");
    Transcript {
        rows: result_lines(&String::from_utf8_lossy(&output.stdout)),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

fn run_dream(otp_root: &Path, entry: &str) -> Transcript {
    eval_dream(otp_root, &probe_eval(entry, &fixtures_dir()))
}

fn eval_dream(otp_root: &Path, expression: &str) -> Transcript {
    let fixtures = fixtures_dir();
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    let output = Command::new(dream_bin())
        .current_dir(scratch.path())
        .arg("erl")
        .arg("-noshell")
        .arg("-pz")
        .arg(&fixtures)
        .arg("-eval")
        .arg(expression)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run DREAM fun-lifecycle probe");
    Transcript {
        rows: result_lines(&String::from_utf8_lossy(&output.stdout)),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

/// The reload half: what a local fun, an external fun and a direct call
/// resolve to after a second generation is loaded, who counts as "running old
/// code", and when a soft purge is refused.
///
/// The load-bearing row is `after_reload`. The dormant LOCAL fun's logical
/// identity is owned only by the distinct generation 1 fixture after the
/// reload, while the external fun and a direct call follow generation 2.
/// DREAM reproduces that result by checking whether current owns the logical
/// `ErlFunEntry` identity, then consulting old only when current does not.
#[test]
fn local_fun_reload_generation_semantics_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let otp = run_otp(&otp_root, "print_reload");
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP fun-lifecycle probe failed:\n{}",
        otp.stderr
    );

    // Assert the OTP contract directly before comparing implementations, so a
    // silently-changed oracle cannot make this test vacuous.
    assert!(
        otp.rows.contains(
            &"after_reload|{{value,{local_from_generation,1}},{value,2},{value,2}}".to_string()
        ),
        "pinned OTP must keep the v1-only local fun on v1 while the external \
         fun and a direct call follow v2:\n{:#?}",
        otp.rows
    );
    assert!(
        otp.rows.contains(
            &"check_process_code_after_reload|{{dormant_local_fun_holder,false},\
              {external_fun_holder,false},{lingering_in_old_code,true},{self,false}}"
                .to_string()
        ),
        "pinned OTP must count only a process EXECUTING old code, never a \
         dormant fun holder:\n{:#?}",
        otp.rows
    );

    let dream = run_dream(&otp_root, "print_reload");
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM fun-lifecycle reload probe failed:\n{}",
        dream.stderr
    );

    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "local-fun reload semantics",
    );
}

/// The purge half: a hard purge must kill the process lingering in the purged
/// generation, leave dormant-fun holders alive, and turn a retained local fun
/// into `badfun` (another generation is current) or `undef` (none is).
///
/// Three FUN-RESOLUTION rows carry the generation contract:
///
/// - `after_hard_purge`: generation 1 is gone and generation 2 is current, so
///   a fun captured from generation 1 raises `badfun` -- it is NOT silently
///   re-resolved against the surviving generation.
/// - `after_delete`: `delete/1` only makes generation 2 old, so a fun captured
///   from it keeps calling the deleted-but-loaded code.
/// - `after_final_purge`: no generation of the module is current at all, so
///   OTP reaches `error_handler:undefined_lambda/3` and raises `undef` rather
///   than `badfun`. Its `tail_local_fun_call` component pins the exact
///   `{Fun, Args, []}` lambda frame and proves that a real tail CallFun omits
///   its helper frame while retaining the outer catcher.
///
/// DREAM used to abort the whole VM here: `code:purge/1` with a process parked
/// inside the old generation dropped the generation without moving the process
/// off it, and the next dispatch faulted. That is fixed, and every row of the
/// contract now matches OTP.
#[test]
fn hard_purge_contract_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let otp = run_otp(&otp_root, "print_purge");
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP fun-purge probe failed:\n{}",
        otp.stderr
    );
    let expected: Vec<&str> = vec![
        "hard_purge_result|true",
        "lingerer_terminal|killed",
        "after_hard_purge|{{local_fun_holder_alive,true},{external_fun_holder_alive,true},\
         {stale_local_fun_call,{error,{badfun,fun_term}}},{external_fun_call,{value,2}},\
         {direct_call,{value,2}}}",
        "delete_result|true",
        "after_delete|{{direct_call,{error,undef}},\
         {local_fun_call,{value,{local_from_generation,2}}},\
         {external_fun_call,{error,undef}},{module_loaded,false}}",
        "final_purge_result|false",
        "after_final_purge|{{local_fun_holder_alive,true},{stale_local_fun_call,{error,undef}},\
         {tail_local_fun_call,{error,undef,{tail_frame_absent,true},\
         {catcher_frame_present,true}}},\
         {external_fun_call,{error,undef}},{direct_call,{error,undef}},{module_loaded,false}}",
    ];
    let expected: Vec<String> = expected.into_iter().map(strip_layout).collect();
    let otp_rows: Vec<String> = otp.rows.iter().map(|row| strip_layout(row)).collect();
    assert_eq!(
        otp_rows, expected,
        "pinned OTP 29.0.5 hard-purge contract changed. This is the reference \
         ADR 0045's R5 package has to satisfy; re-derive it before editing."
    );

    let dream = run_dream(&otp_root, "print_purge");
    // The retired abort. DREAM used to take the VM down before printing a
    // single row, so the terminal is asserted first and on its own: a
    // regression there would otherwise surface as a confusing empty-row diff.
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM must survive `code:purge/1` with a process lingering in the \
         purged generation:\n{}",
        dream.stderr
    );

    assert_result_lines_match(&dream.rows, &otp.rows, &dream.stderr, "hard-purge contract");
}

/// The `erlang:apply/2` route into a local fun, and the shape of the `undef`
/// it raises when the fun's module is gone entirely.
///
/// `apply/2` is a separate dispatch path from the `call_fun` opcodes, and it
/// is the one `erl_eval` takes for every fun it evaluates -- so the shell, an
/// `-eval` expression, and every `apply(Fun, Args)` in ordinary code reach a
/// local fun through here rather than through `call_fun`. It had the same
/// latest-generation resolution the opcodes had.
///
/// The probe is driven from `-eval` rather than a fixture module precisely so
/// the fun arrives by that route. The fun itself is still real bytecode: it is
/// created by `convergence_fun_gen_v1.beam`, the same committed fixture the
/// other two tests load.
///
/// Two observations, both against pinned OTP:
///
/// - after a reload, `apply(Fun, [])` on a fun captured from generation 1
///   still answers generation 1;
/// - with no generation of the module current, the raised `undef` sits on
///   OTP's `error_handler:crash(Fun, Args)` frame -- three elements wide and
///   naming the fun VALUE, not the four-element `{M, F, Args, Loc}` an MFA
///   miss reports. The fun term itself is not comparable across VMs, so the
///   frame is projected through `is_function/1` and `fun_info/2`.
#[test]
fn apply2_local_fun_generation_and_undef_frame_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = fixtures_dir();
    let dir = dir.display();

    let reload = format!(
        "{{ok,B1}} = file:read_file(\"{dir}/convergence_fun_gen_v1.beam\"), \
         {{ok,B2}} = file:read_file(\"{dir}/convergence_fun_gen_v2.beam\"), \
         {{module,convergence_fun_gen}} = \
           code:load_binary(convergence_fun_gen, \"convergence_fun_gen.beam\", B1), \
         F = convergence_fun_gen:make_local(), \
         {{module,convergence_fun_gen}} = \
           code:load_binary(convergence_fun_gen, \"convergence_fun_gen.beam\", B2), \
         io:format(\"apply2_after_reload|~w~n\", [erlang:apply(F, [])]), \
         io:format(\"direct_call_after_reload|~w~n\", [convergence_fun_gen:generation()]), \
         halt()."
    );
    let otp = eval_otp(&otp_root, &reload);
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP apply/2 reload probe failed:\n{}",
        otp.stderr
    );
    // Assert the OTP contract directly, so a silently-changed oracle cannot
    // make the comparison vacuous.
    assert_eq!(
        otp.rows,
        vec![
            "apply2_after_reload|{local_from_generation,1}".to_string(),
            "direct_call_after_reload|2".to_string(),
        ],
        "pinned OTP must apply a dormant local fun against its creating \
         generation while a direct call follows the latest"
    );
    let dream = eval_dream(&otp_root, &reload);
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM apply/2 reload probe failed:\n{}",
        dream.stderr
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "apply/2 local-fun generation",
    );

    let stale = format!(
        "{{ok,B}} = file:read_file(\"{dir}/convergence_fun_gen_v1.beam\"), \
         {{module,convergence_fun_gen}} = \
           code:load_binary(convergence_fun_gen, \"convergence_fun_gen.beam\", B), \
         F = convergence_fun_gen:make_local(), \
         true = code:delete(convergence_fun_gen), \
         false = code:purge(convergence_fun_gen), \
         try F() of V -> io:format(\"unexpected_value|~w~n\", [V]) \
         catch C:R:S -> \
           [T | Rest] = S, \
           io:format(\"class_reason|~w:~w~n\", [C, R]), \
           io:format(\"top_frame_size|~w~n\", [tuple_size(T)]), \
           io:format(\"top_names_a_fun|~w~n\", [is_function(element(1, T))]), \
           io:format(\"top_fun_identity|~w~n\", \
             [{{erlang:fun_info(element(1, T), module), \
                erlang:fun_info(element(1, T), arity), \
                erlang:fun_info(element(1, T), type)}}]), \
           io:format(\"top_args|~w~n\", [element(2, T)]), \
           io:format(\"top_location|~w~n\", [element(3, T)]), \
           io:format(\"caller_frame_present|~w~n\", [Rest =/= []]) \
         end, \
         halt()."
    );
    let otp = eval_otp(&otp_root, &stale);
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP stale-fun frame probe failed:\n{}",
        otp.stderr
    );
    assert_eq!(
        otp.rows,
        vec![
            "class_reason|error:undef".to_string(),
            "top_frame_size|3".to_string(),
            "top_names_a_fun|true".to_string(),
            "top_fun_identity|{{module,convergence_fun_gen},{arity,0},{type,local}}".to_string(),
            "top_args|[]".to_string(),
            "top_location|[]".to_string(),
            "caller_frame_present|true".to_string(),
        ],
        "pinned OTP must raise undef over a three-element frame naming the fun \
         value; re-derive this before editing it"
    );
    let dream = eval_dream(&otp_root, &stale);
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM stale-fun frame probe failed:\n{}",
        dream.stderr
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "stale local-fun undef frame",
    );
}

/// Drop the source-layout whitespace a wrapped string literal carries, so the
/// expectations above can be written across lines and still compare against a
/// single transcript row. `~w` output contains no spaces of its own.
fn strip_layout(row: &str) -> String {
    row.split_whitespace().collect()
}

/// Full OTP bring-up supplies the stable init identity. The minimal Vm
/// process-convergence harness deliberately does not perform that boot.
#[test]
fn local_fun_init_identity_survives_unregister_matching_otp() {
    let Some(otp) = otp_root() else {
        return;
    };
    let expression = "io:format(\"init_identity|~w~n\", \
                      [convergence_fun_identity:stable_init_identity()]), \
         io:format(\"external_pid|~w~n\", \
                   [erlang:fun_info(fun convergence_fun_identity:exported/1, pid)]), halt().";
    let expected = eval_otp(&otp, expression);
    assert_eq!(expected.status, Some(0), "{}", expected.stderr);
    assert_eq!(
        expected.rows,
        [
            "init_identity|{true,true,true,true,true,true,true}",
            "external_pid|{pid,undefined}"
        ]
    );
    let actual = eval_dream(&otp, expression);
    assert_eq!(actual.status, Some(0), "{}", actual.stderr);
    assert_result_lines_match(
        &actual.rows,
        &expected.rows,
        &actual.stderr,
        "stable init identity",
    );
}

/// A fun keeps describing the generation that made it after a purge removes that
/// generation's code: `fun_info/1`, `fun_to_list/1`, printing, the external term
/// format and `is_function/2` answer as before, except that its `name` becomes `[]`
/// with the code gone. Calling it once the same code is loaded again runs that
/// code, as a reload re-binds the fun's entry; with different code loaded it is a
/// `badfun`.
#[test]
fn purged_generation_fun_metadata_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = fixtures_dir();
    let expression = format!(
        "M=convergence_fun_gen, \
         Load=fun(P) -> {{ok,B}}=file:read_file(P), {{module,M}}=code:load_binary(M,\"convergence_fun_gen.beam\",B) end, \
         Describe=fun(F) -> {{[I || I <- erlang:fun_info(F), element(1,I) =/= pid], \
           erlang:fun_info_mfa(F), erlang:fun_to_list(F), \
           lists:flatten(io_lib:format(\"~p\",[F])), is_function(F,0)}} end, \
         Call=fun(F) -> try F() catch C:R -> {{C, element(1, R)}} end end, \
         Load(\"{v1}\"), F=M:make_local(), Before=Describe(F), Wire=term_to_binary(F), \
         true=code:delete(M), _=code:purge(M), \
         io:format(\"unchanged|~w~n\",[Describe(F) =:= Before]), \
         io:format(\"describe|~w~n\",[Describe(F)]), \
         io:format(\"wire|~w~n\",[term_to_binary(F) =:= Wire]), \
         Load(\"{v1}\"), io:format(\"same_code|~w~n\",[Call(F)]), \
         true=code:delete(M), _=code:purge(M), Load(\"{v2}\"), \
         io:format(\"other_code|~w~n\",[Call(F)]), halt().",
        v1 = dir.join("convergence_fun_gen_v1.beam").display(),
        v2 = dir.join("convergence_fun_gen_v2.beam").display(),
    );
    let otp = eval_otp(&otp_root, &expression);
    let dream = eval_dream(&otp_root, &expression);
    assert_eq!(otp.status, Some(0), "OTP: {}", otp.stderr);
    assert_eq!(
        otp.rows.len(),
        5,
        "OTP rows: {:?}\n{}",
        otp.rows,
        otp.stderr
    );
    assert_eq!(dream.status, Some(0), "DREAM: {}", dream.stderr);
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "purged generation fun",
    );
}
