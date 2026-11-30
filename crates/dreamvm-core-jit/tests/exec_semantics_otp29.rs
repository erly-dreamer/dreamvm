#![forbid(unsafe_code)]
//! Differential checks for BEAM arithmetic, tuple operands, spawn, and coverage.

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::{LoadOptions, load_beam_module_with};
use dreamvm_core_code::{CoverageMode, Opcode};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::RawWord;
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use erly_etf::Term;
use micro_oracle_harness::{
    DualExecOutcome, MicroCoreHarness, detached_to_etf_with_code, parse_term_notation,
};

const SOURCE: &str = r#"-module(exec_semantics).
-export([shift/0, record_size/0, wide_tuple/0, spawn_wrappers/0,
         external_arity/0, invalid_fullsweep/0, spawn_fullsweep/0,
         foreign_save_calls/0, coverage/0, seven/1, persistent_reads/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

shift() ->
    [id(1) bsr id(-61), id(-3) bsr id(-62), id(16) bsr id(2)].

record_size() ->
    [erlang:is_record(id({point,42}), point, id(N))
     || N <- [2,3,(1 bsl 32)+2,(1 bsl 59)-1]].

wide_tuple() ->
    T = erlang:make_tuple(id(65537), first, [{65537,last}]),
    [wide_tuple_project:project(id({first})), wide_tuple_project:project(id(T))].

spawn_wrappers() ->
    Link = try spawn_link(id(fun erlang:length/1)) of _ -> accepted
           catch error:badarg -> badarg end,
    Pid = try is_pid(spawn(id({erlang,self}))) catch error:badarg -> false end,
    Mon = try spawn_opt(id({erlang,self}), id([monitor])) of
              {P,R} when is_pid(P), is_reference(R) ->
                  receive
                      {'DOWN',R,process,P,{{badfun,{erlang,self}},[{erlang,apply,2,[]}]}} -> true;
                      {'DOWN',R,process,P,Other} -> Other
                  after 1000 -> timeout
                  end
          catch error:badarg -> false end,
    {Link,Pid,Mon}.

external_arity() ->
    F = id(fun erlang:length/1),
    {P,R} = spawn_opt(F,[monitor]),
    receive
        {'DOWN',R,process,P,{{badarity,{F,[]}},[{erlang,apply,2,[]}]}} -> badarity;
        {'DOWN',R,process,P,Other} -> Other
    after 1000 -> timeout
    end.

invalid_fullsweep() ->
    Bad = fun(N) ->
        try spawn_opt(id(fun() -> ok end), [{fullsweep_after,id(N)}]) of
            _ -> accepted
        catch
            error:badarg:Stack ->
                [{erlang,spawn_opt,_,Info}|_] = Stack,
                case lists:keyfind(error_info, 1, Info) of
                    {error_info,#{cause := Cause}} -> Cause;
                    _ -> badarg
                end
        end
    end,
    ReplyRef = spawn_request(id(fun() -> ok end), [{fullsweep_after,id(invalid)}]),
    Reply = receive
        {spawn_reply,ReplyRef,error,Reason} -> Reason;
        {spawn_reply,ReplyRef,ok,_} -> accepted
    after 1000 -> timeout
    end,
    [Bad(invalid), Bad(-1), Bad((1 bsl 59)-1), Reply].

spawn_fullsweep() ->
    Parent = self(),
    F = fun() -> Parent ! {self(),process_info(self(),fullsweep_after)} end,
    Sync = spawn_opt(F, [{fullsweep_after,3}]),
    Ref = spawn_request(F, [{fullsweep_after,7}]),
    Async = receive {spawn_reply,Ref,ok,Pid} -> Pid after 1000 -> timeout end,
    [receive {Child,Setting} -> Setting after 1000 -> timeout end
     || Child <- [Sync,Async]].

foreign_save_calls() ->
    Parent = self(),
    Child = spawn(fun() -> receive read -> Parent ! process_flag(save_calls,0) end end),
    Old = process_flag(Child, save_calls, 4),
    Child ! read,
    receive Depth -> {Old,Depth} after 1000 -> timeout end.

%% `test_heap` then a seven-element `put_tuple2`, which native code builds out of line.
seven(X) -> {X, X, X, X, X, X, X}.

%% Every put leaves the binding in a newer literal area than the reader's heap
%% has seen; matching the value read back must read that area.
persistent_reads() -> persistent_reads(id(300), 0).

persistent_reads(0, Mismatches) -> Mismatches;
persistent_reads(N, Mismatches) ->
    persistent_term:put({?MODULE, k}, {value, integer_to_list(N)}),
    case persistent_term:get({?MODULE, k}) of
        {value, _} -> persistent_reads(N - 1, Mismatches);
        _ -> persistent_reads(N - 1, Mismatches + 1)
    end.

coverage() ->
    code:reset_coverage(cov_shared_line),
    cov_shared_line:first(),
    {code:get_coverage(function,cov_shared_line),
     code:get_coverage(line,cov_shared_line),
     code:get_coverage(cover_id_line,cov_shared_line)}.
"#;

const COVERAGE_SOURCE: &str = r#"-module(cov_shared_line).
-export([first/0,second/0]).
first() -> ok. second() -> ok.
"#;

fn compile(otp: &OtpInstallation, dir: &Path, file: &str, source: &str, flags: &[&str]) -> Vec<u8> {
    let erl = dir.join(file);
    std::fs::write(&erl, source).unwrap();
    let output = output_bounded(
        Command::new(otp.executable("erlc").unwrap())
            .args(flags)
            .current_dir(dir)
            .arg(&erl)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(5),
    );
    assert!(
        output.status.success(),
        "erlc: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read(erl.with_extension("beam")).unwrap()
}

fn compare(function: &str) {
    let otp = OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let bytes = compile(&otp, dir, "exec_semantics.erl", SOURCE, &[]);
    let mut harness = MicroCoreHarness::new();
    if function == "wide_tuple" {
        let project = compile(
            &otp,
            dir,
            "wide_tuple_project.S",
            include_str!("fixtures/wide_tuple_project.S"),
            &[],
        );
        harness.load_beam_bytes(&project, "wide_tuple_project");
    }
    let setup = if function == "coverage" {
        let cov_bytes = compile(
            &otp,
            dir,
            "cov_shared_line.erl",
            COVERAGE_SOURCE,
            &["+line_coverage"],
        );
        let module = load_beam_module_with(
            &cov_bytes,
            &harness.atoms,
            LoadOptions {
                coverage_mode: CoverageMode::LineCounters,
                ..LoadOptions::default()
            },
        )
        .unwrap();
        Arc::get_mut(&mut harness.code_server)
            .unwrap()
            .register_module(module);
        "code:set_coverage_mode(line_counters), {module,cov_shared_line} = code:ensure_loaded(cov_shared_line),"
    } else {
        ""
    };
    harness.load_beam_bytes(&bytes, "exec_semantics");
    let expected = otp_eval(&otp, dir, &format!("{setup} exec_semantics:{function}()"));
    assert_eq!(
        harness.call_dual("exec_semantics", function, &[], true),
        DualExecOutcome::Value(expected),
        "{function} must match pinned OTP"
    );
}

/// The value pinned OTP prints for `expr`, run with the modules compiled into `dir`.
fn otp_eval(otp: &OtpInstallation, dir: &Path, expr: &str) -> Term {
    let output = output_bounded(
        Command::new(otp.executable("erl").unwrap())
            .current_dir(dir)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "+S",
                "1:1",
                "-noshell",
                "-kernel",
                "logger_level",
                "emergency",
                "-pa",
                ".",
                "-eval",
            ])
            .arg(format!("io:format(\"~w\", [begin {expr} end]), halt().")),
        Duration::from_secs(5),
    );
    assert!(
        output.status.success(),
        "erl: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    parse_term_notation(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

#[test]
fn negative_right_shift_promotes_to_bignum() {
    compare("shift");
}

#[test]
fn record_size_compares_the_full_integer() {
    compare("record_size");
}

#[test]
fn wide_tuple_preserves_arity_and_element_operands() {
    compare("wide_tuple");
}

#[test]
fn spawn_accepts_only_the_wrapper_arguments() {
    compare("spawn_wrappers");
}

#[test]
fn external_spawn_reports_badarity_in_the_child() {
    compare("external_arity");
}

#[test]
fn spawn_rejects_invalid_fullsweep_after() {
    compare("invalid_fullsweep");
}

#[test]
fn spawned_process_reads_its_fullsweep_after() {
    compare("spawn_fullsweep");
}

#[test]
fn first_foreign_save_calls_update_survives() {
    compare("foreign_save_calls");
}

#[test]
fn functions_on_the_same_line_have_independent_coverage() {
    compare("coverage");
}

#[test]
fn native_match_reads_a_fresh_persistent_term_value() {
    compare("persistent_reads");
}

/// A turn can end at any instruction: the interpreter stops wherever its reductions
/// run out, and native code stops after an instruction it runs out of line. The next
/// turn must resume there even when the compiled code has no native entry at that pc.
#[test]
fn native_turn_resumes_at_an_instruction_without_native_entry() {
    let otp = OtpInstallation::discover().unwrap();
    otp.require_canonical_beam().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let bytes = compile(&otp, dir, "exec_semantics.erl", SOURCE, &[]);
    let expected = otp_eval(&otp, dir, "exec_semantics:seven(5)");

    let mut harness = MicroCoreHarness::new();
    harness.load_beam_bytes(&bytes, "exec_semantics");
    let mut cluster = SimCluster::with_code_and_atoms(
        1,
        0xC0DE_2905,
        Arc::clone(&harness.code_server),
        Arc::clone(&harness.atoms),
    );
    let pid = cluster.spawn_beam_mfa(
        "exec_semantics",
        "seven",
        &[DetachedTerm::immediate(RawWord::small(5))],
    );
    for shard in &mut cluster.shards {
        shard.drain_spawns_and_signals();
    }
    let (sched, _, slot) = pid.as_pid().unwrap();
    let actor = cluster.shards[sched as usize].slots[slot as usize]
        .as_mut()
        .unwrap();
    // Resume past the heap test, as a turn that ended there would.
    let module = cluster
        .code_server
        .get_active(cluster.atoms.intern("exec_semantics"));
    let module = module.unwrap();
    let pc = actor.hot.pc as usize;
    assert_eq!(module.insns[pc].op_byte(), Opcode::BTestHeap as u8);
    assert_eq!(module.insns[pc + 1].op_byte(), Opcode::BPutTuple as u8);
    actor.hot.pc += 1;

    harness
        .jit
        .run_sim_cluster_until_quiescent(&mut cluster, 1_000, 100)
        .unwrap();
    let record = cluster.completed_record(pid).unwrap();
    let returned = record.normal_return.as_ref().unwrap_or_else(|| {
        panic!(
            "seven/1 did not return: exit reason {:?}",
            record.exit_reason
        )
    });
    let lits = harness.code_server.global_literals();
    assert_eq!(
        detached_to_etf_with_code(returned, &harness.atoms, &lits, Some(&harness.code_server)),
        expected
    );
}
