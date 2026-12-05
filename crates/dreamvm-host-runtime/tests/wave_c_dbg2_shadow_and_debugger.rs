//! End-to-end Wave C `Batch DBG-2` (Part 1) integration suite:
//! - `ShadowRing` loop collapse (`A->A` self-loop and `A->B->A->B` mutual-loop collapse,
//!   `{dreamvm_elided_gap, K}`, `dreamvm_debug:shadow_stack/1,2` armed here with explicit small
//!   `head => 3, tail => 4` rings (the product defaults are `16` head + `48` tail) and
//!   `ANY_RECENT_CRASH` automatic post-crash arming on respawn with `0 B` quiescent cost).
//! - Stitched 4-language stacktraces across Rust (`with_process` `BoundaryMarker`), Erlang (`.erl`),
//!   Elixir (`.ex`), and Gleam `1.19.2` (`.gleam`).
//! - Per-actor CoW `ModuleGenerationSlot.instrumented` line breakpoints on standard `.beam`
//!   bytecode (without `+beam_debug_info`), `process` / `tree` / dev-only `node` freeze scopes,
//!   the `dev_mode_required` guardrail for out-of-scope freezes, and an explicit lease `thaw`.

#![forbid(unsafe_code)]
#![cfg(feature = "beam-std")]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_host_runtime::logging::crashdump::read_crashdump;
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::Bytes;
use dreamvm_test_toolchain::output_bounded;
use erly_symbols::Atom;

fn compile_ex(dir: &Path, name: &str, beam_name: &str, src: &str) -> Vec<u8> {
    let elixir = dreamvm_test_toolchain::ElixirInstallation::discover().expect("discover Elixir");
    let ex_path = dir.join(format!("{name}.ex"));
    std::fs::write(&ex_path, src).expect("write .ex");
    let out = output_bounded(
        Command::new(elixir.executable("elixirc").expect("elixirc"))
            .arg("--ignore-module-conflict")
            .arg("-o")
            .arg(dir)
            .arg(&ex_path),
        Duration::from_secs(30),
    );
    assert!(
        out.status.success(),
        "elixirc failed for {name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{beam_name}.beam"))).expect("read elixir .beam")
}

fn pinned_gleam() -> std::path::PathBuf {
    let out = output_bounded(
        Command::new("mise").args(["which", "gleam"]),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "mise which gleam failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
}

fn compile_gleam(dir: &Path, mod_name: &str, src: &str) -> Vec<u8> {
    let proj = dir.join(format!("gleam_{mod_name}"));
    let src_dir = proj.join("src");
    std::fs::create_dir_all(&src_dir).expect("mkdir gleam src");
    std::fs::write(
        proj.join("gleam.toml"),
        format!("name = \"{mod_name}\"\nversion = \"0.1.0\"\ntarget = \"erlang\"\n"),
    )
    .expect("write gleam.toml");
    std::fs::write(src_dir.join(format!("{mod_name}.gleam")), src).expect("write .gleam");
    let out = output_bounded(
        Command::new(pinned_gleam()).arg("build").current_dir(&proj),
        Duration::from_secs(60),
    );
    assert!(
        out.status.success(),
        "gleam build failed for {mod_name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_path = proj
        .join("build")
        .join("dev")
        .join("erlang")
        .join(mod_name)
        .join("ebin")
        .join(format!("{mod_name}.beam"));
    std::fs::read(beam_path).expect("read gleam .beam")
}

const PROBE_ERL: &str = r#"-module(dbg2_probe).
-export([
    entry_4lang/1,
    capture_4lang_stack/0,
    verify_shadow_and_auto_arm/0,
    crash_worker/1,
    verify_cow_bp_and_scoped_freeze/0,
    bp_target/1
]).

entry_4lang(X) ->
    Val = 'Elixir.Dbg2ExBridge':forward_to_gleam(X),
    {ok, Val}.

capture_4lang_stack() ->
    try dbg2_probe:entry_4lang(-5)
    catch
        %% The Gleam leaf's `panic as` raises the Gleam panic map; matching it
        %% pins the crash origin before the frame order is asserted.
        error:#{gleam_error := panic, message := <<"negative_gleam_input">>} : Stack ->
            {[Module || {Module, _Function, _Arity, _Info} <- Stack],
             iolist_to_binary(io_lib:format("~p", [Stack]))}
    end.

verify_shadow_and_auto_arm() ->
    try {ok, verify_shadow_and_auto_arm_inner()}
    catch Class:Reason:Stack ->
        {err, iolist_to_binary(io_lib:format("~p:~p @ ~p", [Class, Reason, Stack]))}
    end.

verify_shadow_and_auto_arm_inner() ->
    %% Unarmed stacktrace has zero `{elided, true}` tags:
    UnarmedClean = try chain_entry(unarmed) catch error:badarith:S0 ->
        not lists:any(fun
            ({_, _, _, Info}) when is_list(Info) -> proplists:get_value(elided, Info, false);
            (_) -> false
        end, S0)
    end,
    true = UnarmedClean,

    %% Arm with small head/tail (`head => 3, tail => 4`) to prove head+gap+tail & loop collapse!
    ok = dreamvm_debug:shadow_stack(self(), #{head => 3, tail => 4}),
    ArmedCheck = try chain_entry(armed) catch error:badarith:S1 ->
        HasSelfRepeat = lists:any(fun
            ({dbg2_probe, self_tail_loop, 1, Info}) ->
                proplists:get_value(elided, Info) =:= true andalso
                proplists:get_value(repeats, Info, 0) >= 500;
            (_) -> false
        end, S1),
        HasMutual = lists:any(fun
            ({dbg2_probe, ping, 1, Info}) ->
                proplists:get_value(repeats, Info, 0) >= 299;
            (_) -> false
        end, S1),
        HasGap = lists:any(fun
            ({dreamvm_elided_gap, K}) when K > 0 -> true;
            (_) -> false
        end, S1),
        {HasSelfRepeat, HasMutual, HasGap}
    end,
    {true, true, true} = ArmedCheck,
    ok = dreamvm_debug:shadow_stack(self(), false),

    %% Automatic post-crash arming (`ANY_RECENT_CRASH`):
    %% Crash #1 of `dbg2_probe:crash_worker/1` runs unarmed; Respawn #2 auto-arms `SHADOW_STACK`!
    {Pid1, Ref1} = spawn_monitor(?MODULE, crash_worker, [0]),
    receive {'DOWN', Ref1, process, Pid1, {badarith, _}} -> ok end,
    {Pid2, Ref2} = spawn_monitor(?MODULE, crash_worker, [0]),
    receive {'DOWN', Ref2, process, Pid2, {badarith, _}} -> ok end,
    {ok, SnapCbor} = dreamvm:snapshot(#{tier => section, sections => [incidents, shadow_stacks]}),
    {ok, Pid1, Pid2, SnapCbor}.

crash_worker(N) ->
    crash_tail_a(N).
crash_tail_a(N) ->
    crash_tail_b(N + 1).
crash_tail_b(N) ->
    100 div (N - 1).

chain_entry(_Mode) ->
    self_tail_loop(500).

self_tail_loop(0) -> hop1(1);
self_tail_loop(N) -> self_tail_loop(N - 1).

hop1(X) -> hop2(X + 1).
hop2(X) -> hop3(X + 1).
hop3(X) -> hop4(X + 1).
hop4(X) -> hop5(X + 1).
hop5(X) -> hop6(X + 1).
hop6(X) -> hop7(X + 1).
hop7(X) -> hop8(X + 1).
hop8(_X) -> ping(300).

ping(0) -> leaf_div0(0);
ping(N) -> pong(N).
pong(N) -> ping(N - 1).

leaf_div0(Zero) -> 1 div Zero.

bp_target_line() -> ?LINE + 2.
bp_target(X) ->
    A = X + 10,
    B = A * 2,
    B + 1.

verify_cow_bp_and_scoped_freeze() ->
    %% Set CoW breakpoint on `bp_target/1` (no `+beam_debug_info` needed!):
    TargetLine = bp_target_line(),
    {ok, VLine} = dreamvm_debug:breakpoint(?MODULE, TargetLine, true),
    true = is_integer(VLine) andalso VLine >= TargetLine,
    {ok, #{instrumented := true, lines := [VLine]}} = dreamvm_debug:breakpoints(?MODULE),

    %% Unarmed caller (`DEBUG_BREAK == 0`) runs `bp_target(5)` without stopping!
    31 = bp_target(5),

    %% Armed process (`DEBUG_BREAK == 1`) hits the CoW breakpoint and suspends in `process` scope!
    Self = self(),
    ArmedPid = spawn(fun() ->
        receive go ->
            Res = ?MODULE:bp_target(7),
            Self ! {done_armed, Res}
        end
    end),
    ok = dreamvm_debug:arm_break(ArmedPid, true),
    ArmedPid ! go,
    wait_until_suspended(ArmedPid, 50),
    {status, suspended} = erlang:process_info(ArmedPid, status),

    %% `node` freeze without `+D` is refused with `dev_mode_required` + guardrail event:
    {error, {dev_mode_required, _Hint}} = dreamvm_debug:freeze(ArmedPid, node),
    Guardrails = dreamvm_debug:guardrails(),
    true = length(Guardrails) >= 1,

    %% Clear last breakpoint -> `instrumented` drops immediately!
    {ok, _} = dreamvm_debug:breakpoint(?MODULE, VLine, false),
    {ok, #{instrumented := false, lines := []}} = dreamvm_debug:breakpoints(?MODULE),

    %% Tree freeze on a parent + child worker, then explicit `thaw`:
    TreeRoot = spawn(fun() ->
        Child = spawn_link(fun() -> receive stop -> ok end end),
        Self ! {tree_ready, Child},
        receive stop -> ok end
    end),
    ChildPid = receive {tree_ready, C} -> C end,
    %% The two-arity `freeze` uses the default 120-second lease, so expiry can
    %% never satisfy the explicit `thaw` assertion below.
    {ok, LeaseId, Frozen} = dreamvm_debug:freeze(TreeRoot, tree),
    %% The tree scope freezes exactly the root and its linked child: no
    %% extra members, and both present.
    true = lists:sort(Frozen) =:= lists:sort([TreeRoot, ChildPid]),
    wait_until_suspended(ChildPid, 50),
    ok = dreamvm_debug:thaw(LeaseId),
    %% Observe resumption: the thawed child processes its queued `stop` mail
    %% and exits normally (a still-suspended process would time out here).
    ResumeRef = erlang:monitor(process, ChildPid),
    ChildPid ! stop,
    receive
        {'DOWN', ResumeRef, process, ChildPid, normal} -> ok
    after 5000 ->
        erlang:error(child_did_not_resume_after_thaw)
    end,
    exit(TreeRoot, kill),
    exit(ArmedPid, kill),
    ok.

wait_until_suspended(_Pid, 0) -> erlang:error(not_suspended_in_time);
wait_until_suspended(Pid, Tries) ->
    case erlang:process_info(Pid, status) of
        {status, suspended} -> ok;
        _ ->
            erlang:yield(),
            timer:sleep(2),
            wait_until_suspended(Pid, Tries - 1)
    end.
"#;

#[tokio::test]
async fn shadow_ring_collapses_loops_auto_arms_on_respawn_and_stitches_4_languages() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");

    let gleam_beam = compile_gleam(
        tmp.path(),
        "dbg2_gleam_leaf",
        r#"pub fn fail_if_neg(x: Int) -> Int {
  let y = x + 1
  case y > 0 {
    True -> y
    False -> panic as "negative_gleam_input"
  }
}
"#,
    );

    let ex_beam = compile_ex(
        tmp.path(),
        "dbg2_ex_bridge",
        "Elixir.Dbg2ExBridge",
        r#"defmodule Dbg2ExBridge do
  def forward_to_gleam(x) do
    res = :dbg2_gleam_leaf.fail_if_neg(x)
    res + 10
  end
end
"#,
    );

    let erl_path = tmp.path().join("dbg2_probe.erl");
    std::fs::write(&erl_path, PROBE_ERL).expect("write erl");
    let erl_out = output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(tmp.path())
            .arg(&erl_path),
        Duration::from_secs(30),
    );
    assert!(
        erl_out.status.success(),
        "erlc compiling dbg2_probe failed: {}",
        String::from_utf8_lossy(&erl_out.stderr)
    );
    let erl_beam = std::fs::read(tmp.path().join("dbg2_probe.beam")).expect("read erl beam");

    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(gleam_beam)
            .with_beam_bytes(ex_beam)
            .with_beam_bytes(erl_beam),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(10);

    // 1. Verify `ShadowRing` loop collapse (`A->A` x500, `A->B->A->B` x300), gap rollover,
    //    and `ANY_RECENT_CRASH` automatic post-crash arming on respawn #2!
    let (tag_a, inner): (Atom, (Atom, erly_symbols::Pid, erly_symbols::Pid, Bytes)) = node
        .eval(
            "dbg2_probe",
            "verify_shadow_and_auto_arm",
            Vec::<i64>::new(),
            timeout,
        )
        .await
        .expect("verify_shadow_and_auto_arm");
    let (inner_ok, pid1, pid2, snap_bytes) = inner;
    assert_eq!(inner_ok.as_str(), "ok", "inner result must be `ok`");
    assert_eq!(
        tag_a.as_str(),
        "ok",
        "verify_shadow_and_auto_arm failed: {}",
        String::from_utf8_lossy(snap_bytes.as_slice())
    );
    let dump = read_crashdump(snap_bytes.as_slice()).expect("decode CBOR snapshot");
    let crashed_pid = |pid: &erly_symbols::Pid| format!("<0.{}.{}>", pid.id(), pid.serial());
    let pid1_str = crashed_pid(&pid1);
    let pid2_str = crashed_pid(&pid2);
    let first = dump
        .incidents
        .iter()
        .find(|i| i.crashed_pid == pid1_str)
        .unwrap_or_else(|| panic!("no incident for crashed pid {pid1_str}: {dump:?}"));
    let second = dump
        .incidents
        .iter()
        .find(|i| i.crashed_pid == pid2_str)
        .unwrap_or_else(|| panic!("no incident for crashed pid {pid2_str}: {dump:?}"));
    // Crash #1 ran unarmed, so its incident must carry no ShadowRing frames;
    // the auto-arm transition shows up as frames appearing on respawn #2.
    assert!(
        first.shadow_frames.is_empty(),
        "crash #1 must not have ShadowRing frames (it ran unarmed): {first:?}"
    );
    assert!(
        !second.shadow_frames.is_empty(),
        "respawn #2 of crash_worker must have auto-armed ShadowRing frames: {second:?}"
    );
    assert!(
        second
            .shadow_frames
            .iter()
            .any(|s| s.contains("crash_tail_a") || s.contains("crash_tail_b")),
        "expected elided crash_tail frames in {second:?}"
    );
    assert_ne!(second.fingerprint, 0);
    assert!(second.occurrence >= 2);
    assert!(
        !dump.shadow_stacks.is_empty(),
        "expected populated shadow_stacks section in CBOR snapshot"
    );

    // 2. Verify stitched 4-language stacktrace (`Rust with_process -> Erlang -> Elixir -> Gleam`)!
    let (frame_modules, stack_bytes): (Vec<Atom>, Bytes) = node
        .with_process(async |proc| {
            proc.apply::<i64, (Vec<Atom>, Bytes)>("dbg2_probe", "capture_4lang_stack", &[])
                .await
                .expect("capture_4lang_stack")
        })
        .await
        .expect("with_process");
    // The stack frame tuples are innermost first, so the stitched languages
    // must appear in call order Gleam -> Elixir -> Erlang -> Rust boundary,
    // and each language's frames must carry its own source filename.
    let names: Vec<&str> = frame_modules.iter().map(Atom::as_str).collect();
    let pick = |needle: &str| {
        names
            .iter()
            .position(|m| m.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle} frame in stitched stack: {names:?}"))
    };
    let gleam_idx = pick("dbg2_gleam_leaf");
    let ex_idx = pick("Dbg2ExBridge");
    let erl_idx = pick("dbg2_probe");
    let boundary_idx = pick("dreamvm_boundary");
    assert!(
        gleam_idx < ex_idx && ex_idx < erl_idx && erl_idx < boundary_idx,
        "stitched stack frame tuples must be ordered innermost-first \
         (Gleam -> Elixir -> Erlang -> Rust boundary): {names:?}"
    );
    let stack_text = String::from_utf8_lossy(stack_bytes.as_slice());
    assert!(
        stack_text.contains("src/dbg2_gleam_leaf.gleam"),
        "missing Gleam .gleam filename on the Gleam frame: {stack_text}"
    );
    assert!(
        stack_text.contains("dbg2_ex_bridge.ex"),
        "missing Elixir .ex filename on the Elixir frame: {stack_text}"
    );
    assert!(
        stack_text.contains("dbg2_probe.erl"),
        "missing Erlang .erl filename on the Erlang frame: {stack_text}"
    );

    // 3. Verify per-actor CoW line breakpoints on standard `.beam` + `process`/`tree`/`node` freeze scopes!
    let bp_res: Atom = node
        .eval(
            "dbg2_probe",
            "verify_cow_bp_and_scoped_freeze",
            Vec::<i64>::new(),
            timeout,
        )
        .await
        .expect("verify_cow_bp_and_scoped_freeze");
    assert_eq!(bp_res.as_str(), "ok");

    assert_eq!(vm.stop().await.expect("stop vm"), ShutdownOutcome::Drained);
}
