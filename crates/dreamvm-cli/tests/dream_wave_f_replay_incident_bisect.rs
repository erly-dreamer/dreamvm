//! Wave F Batch 2 end-to-end CLI & engine integration tests covering:
//! 1. `dreamvm debug export` reconstructing a `.sim.cbor` scenario from a crash-frozen CBOR
//!    snapshot (`FlightRing` + `CausalToken` + `StateLineage` + mailbox heads) with `ddmin`
//!    schedule shrinking, followed by `dreamvm test --sim --scenario <out.sim.cbor>` bit-exact
//!    verification!
//! 2. `dreamvm debug replay` (`goto`, `step-back` bounded by periodic zero-swizzle
//!    `ActorSliceCheckpoint`s `O(checkpoint_interval)`, `step-cause` happens-before jumping
//!    backward across simulated nodes/schedulers from `T_recv` to `T_send`, and counterfactual
//!    branching healing/partitioning/dropping timers/permuting turns)!
//! 3. `dreamvm debug dap` advertising `"supportsStepBack": true` and stepping backward across
//!    CoW line breakpoints via zero-swizzle `ActorSliceCheckpoint` restore!
//! 4. `dreamvm debug bisect --scenario <path> --good <rev> --bad <rev>` over a real multi-commit
//!    temporary `git` repository:
//!    - pinpointing the exact culprit commit across multiple commits,
//!    - handling `125` build-error commits cleanly via `skip`, and
//!    - reporting `"scenario input surface diverged at <commit>"` cleanly when the scenario
//!      entrypoint/input schema diverged!

#![forbid(unsafe_code)]

use std::io::Cursor;
use std::path::Path;
use std::process::{Command, Stdio};

use assert_cmd::cargo::cargo_bin_cmd;
use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::snapshot_cbor::{
    SnapshotOptions, capture_live_crashdump, format_pid_for_dump,
};
use dreamvm_host_runtime::logging::crashdump::write_crashdump;
use dreamvm_test::toolchain::output_bounded;
use serde_json::{Value, json};

const REPLAY_BISECT_ERL: &str = r#"-module(wave_f_replay_mod).
-export([
    sim_entry/0,
    peer_responder/0,
    sender_worker/1,
    dap_stepping_entry/0,
    dap_helper/1,
    sim_peer_entry/0,
    multinode_entry/0, dap_spawning_entry/0
]).

peer_responder() ->
    receive
        {ping_peer, From} ->
            From ! {peer_ack, erlang:node()},
            peer_responder()
    end.

sender_worker(Target) ->
    Target ! {mutate, 10},
    Target ! {mutate, 20},
    Target ! {trigger_crash, bad_payload}.

sim_entry() ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    {ok, _} = dreamvm:context(<<"POST /v1/replay">>),
    Pid = spawn(?MODULE, sender_worker, [self()]),
    _ = Pid,
    loop_state(0).

loop_state(Acc) ->
    receive
        {mutate, Delta} ->
            loop_state(Acc + Delta);
        {trigger_crash, Why} ->
            %% Optional timer so counterfactual drop-timers / partition branches exercise SimDriver:
            _T = erlang:send_after(50, self(), late_tick),
            erlang:error({replay_boom, Why, Acc, [233]})
    end.

dap_stepping_entry() ->
    A = dap_helper(10),
    B = dap_helper(A + 5),
    B.

dap_helper(X) ->
    Y = X * 2,
    Y + 1.

sim_peer_entry() ->
    receive
        {ping_peer, From, Seq} ->
            From ! {peer_ack, erlang:node(), Seq},
            sim_peer_entry()
    end.

multinode_entry() ->
    {ok, _} = dreamvm:context(<<"RPC /v1/multinode">>),
    {sim_peer, 'node_b@sim'} ! {ping_peer, self(), 1},
    receive
        {peer_ack, 'node_b@sim', 1} ->
            {sim_peer, 'node_b@sim'} ! {ping_peer, self(), 2},
            receive
                {peer_ack, 'node_b@sim', 2} -> ok
            after 50 ->
                {sim_peer, 'node_b@sim'} ! {ping_peer, self(), 2},
                receive
                    {peer_ack, 'node_b@sim', 2} -> ok
                after 50 ->
                    erlang:error(multinode_partition_timeout)
                end
            end
    after 100 ->
        erlang:error(first_rpc_failed)
    end.

dap_spawning_entry() ->
    A = dap_helper(1),
    _C1 = spawn(fun() -> ok end),
    B = dap_helper(A + 2),
    _C2 = spawn(fun() -> ok end),
    C = dap_helper(B + 3),
    C.
"#;

fn compile_erl_to_dir(erl_src: &str, mod_name: &str, out_dir: &Path) -> std::path::PathBuf {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    std::fs::create_dir_all(out_dir).expect("mkdir");
    let erl_path = out_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).expect("write erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("+debug_info")
        .arg("-o")
        .arg(out_dir)
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed for {mod_name}");
    out_dir.join(format!("{mod_name}.beam"))
}

#[test]
fn incident_export_debug_replay_step_back_step_cause_counterfactual_and_dap() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_path = compile_erl_to_dir(REPLAY_BISECT_ERL, "wave_f_replay_mod", tmp.path());
    let beam_bytes = std::fs::read(&beam_path).expect("read beam");

    // 1. Run crashing workload in SimCluster and write crash-frozen CBOR dump:
    let mut sim = SimCluster::new(2, 0xABCD_2026);
    let loaded = load_beam_module(&beam_bytes, &sim.atoms).expect("load module");
    sim.load_beam_module(loaded, 1_000, 1_000)
        .expect("commit module");
    let root = sim.spawn_beam_mfa("wave_f_replay_mod", "sim_entry", &[]);
    let turns = sim.run_until_quiescent(1_000, 2_000);
    assert!(
        turns > 0 && turns < 2_000,
        "the workload must reach quiescence before the turn cap, ran {turns} turns"
    );
    let root_record = sim.completed_record(root).expect("root process completed");
    assert!(
        root_record
            .uncaught_exception
            .as_ref()
            .is_some_and(|(class, _)| *class == dreamvm_core_word::ATOM_ERROR),
        "the root must have crashed with an error exception: {root_record:?}"
    );

    let dump = capture_live_crashdump(
        &sim.dir,
        Some(&sim.code_server),
        &sim.atoms,
        &SnapshotOptions {
            slogan: "replay_boom_incident".to_owned(),
            ..SnapshotOptions::default()
        },
    );
    let dump_path = tmp.path().join("incident.cbor");
    let mut dump_bytes = Vec::new();
    write_crashdump(&dump, &mut dump_bytes).expect("encode crashdump");
    std::fs::write(&dump_path, &dump_bytes).expect("write crashdump");

    // Verify `dreamvm debug lineage <dump.cbor> --json`:
    let lin_out = cargo_bin_cmd!("dreamvm")
        .args(["debug", "lineage", dump_path.to_str().unwrap(), "--json"])
        .output()
        .expect("debug lineage");
    assert!(lin_out.status.success());
    let lin_json: Value = serde_json::from_slice(&lin_out.stdout).expect("json");
    let root_pid = format_pid_for_dump(root);
    let incident = dump
        .incidents
        .iter()
        .find(|inc| inc.crashed_pid == root_pid)
        .expect("the dump must hold the root's incident");
    assert!(
        incident
            .exit_reason
            .starts_with("{{replay_boom,bad_payload,30,"),
        "the root must crash with error:{{replay_boom,bad_payload,30,_}}: {}",
        incident.exit_reason
    );
    let root_lineage: Vec<&Value> = lin_json["lineage_incidents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["crashed_pid"] == root_pid.as_str())
        .collect();
    assert_eq!(
        root_lineage.len(),
        1,
        "expected exactly one StateLineage row for the crashed root {root_pid}: {lin_json}"
    );
    assert!(
        !root_lineage[0]["transitions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the root's lineage row must carry its state transitions: {lin_json}"
    );

    // 2. Export `.sim.cbor` scenario via `dreamvm debug export`:
    // A space in the name exercises the quoting of the suggested commands.
    let scenario_path = tmp.path().join("exported scenario.sim.cbor");
    let exp_out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "export",
            "--dump",
            dump_path.to_str().unwrap(),
            "--pa",
            tmp.path().to_str().unwrap(),
            "--module",
            "wave_f_replay_mod",
            "--function",
            "sim_entry",
            "--out",
            scenario_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("debug export");
    assert!(
        exp_out.status.success(),
        "debug export stderr: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let exp_json: Value = serde_json::from_slice(&exp_out.stdout).expect("export json");
    assert_eq!(exp_json["status"], "exported");
    assert!(scenario_path.is_file());
    // The suggested replay commands carry the code path the scenario needs.
    let next_replay = exp_json["next_verbs"][1].as_str().expect("replay verb");
    assert!(
        next_replay.starts_with("dreamvm debug replay ") && next_replay.contains(" --pa "),
        "{next_replay}"
    );
    // The suggested replay runs as printed, quoting included.
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_dreamvm")).parent().unwrap();
    let search_path = std::env::join_paths(std::iter::once(bin_dir.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let mut suggested = Command::new("sh");
    suggested
        .arg("-c")
        .arg(next_replay)
        .env("PATH", &search_path)
        .stdin(Stdio::null());
    let replayed = output_bounded(&mut suggested, std::time::Duration::from_secs(60));
    assert!(
        replayed.status.success(),
        "`{next_replay}` failed: {}",
        String::from_utf8_lossy(&replayed.stderr)
    );

    // An export whose write fails leaves the previous scenario intact. With the file size
    // limit at zero (and `SIGXFSZ` ignored), writing the new scenario fails with `EFBIG`.
    let exported = std::fs::read(&scenario_path).unwrap();
    let mut limited = Command::new("sh");
    limited
        .arg("-c")
        .arg(r#"ulimit -f 0 && trap '' XFSZ && exec "$0" "$@""#)
        .arg(env!("CARGO_BIN_EXE_dreamvm"))
        .args(["debug", "export", "--dump"])
        .arg(&dump_path)
        .arg("--pa")
        .arg(tmp.path())
        .args(["--module", "wave_f_replay_mod", "--out"])
        .arg(&scenario_path)
        .stdin(Stdio::null());
    let failed = output_bounded(&mut limited, std::time::Duration::from_secs(60));
    let failed_stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success() && failed_stderr.contains("failed writing"),
        "the size-limited export must fail at its write: {failed_stderr}"
    );
    assert_eq!(
        std::fs::read(&scenario_path).unwrap(),
        exported,
        "a failed export must not truncate the previous scenario"
    );

    // A code path without `.beam` files is refused before any replay runs.
    let empty_ebin = tmp.path().join("empty_ebin");
    std::fs::create_dir(&empty_ebin).unwrap();
    let no_code = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "export",
            "--dump",
            dump_path.to_str().unwrap(),
            "--pa",
        ])
        .arg(&empty_ebin)
        .arg("--out")
        .arg(tmp.path().join("unused.sim.cbor"))
        .output()
        .expect("debug export without code");
    let no_code_stderr = String::from_utf8_lossy(&no_code.stderr);
    assert!(
        !no_code.status.success() && no_code_stderr.contains("hold no .beam files"),
        "{no_code_stderr}"
    );

    // Verify `dreamvm test --sim --scenario <exported.sim.cbor>` reproduces deterministically:
    let sim_repro = cargo_bin_cmd!("dreamvm")
        .args([
            "test",
            "--sim",
            "--scenario",
            scenario_path.to_str().unwrap(),
            "--pa",
            tmp.path().to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("test --sim --scenario");
    assert_eq!(
        sim_repro.status.code(),
        Some(1),
        "reproducer scenario should fail with exit code 1, stderr: {}",
        String::from_utf8_lossy(&sim_repro.stderr)
    );
    let sim_json: Value = serde_json::from_slice(&sim_repro.stdout).expect("sim json");
    assert_eq!(sim_json["reproduced"], true);
    assert_eq!(sim_json["bit_identical_digest"], true);

    // 3. Run `dreamvm debug replay` with `--checkpoint-interval 2`, `step-cause`, `step-back 1`,
    //    and counterfactual branching (`--branch-drop-timers`, `--branch-permute`):
    let replay_out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "replay",
            scenario_path.to_str().unwrap(),
            "--pa",
            tmp.path().to_str().unwrap(),
            "--checkpoint-interval",
            "2",
            "--step-cause",
            "--command",
            "goto 3; step-back 1",
            "--branch-drop-timers",
            "--branch-permute",
            "--json",
        ])
        .output()
        .expect("debug replay");
    assert!(
        replay_out.status.success(),
        "debug replay stderr: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let rep_json: Value = serde_json::from_slice(&replay_out.stdout).expect("replay json");
    let events = rep_json["events"].as_array().expect("events array");
    assert!(
        events.iter().any(|e| {
            e["action"] == "step_back"
                && e["replay_steps_from_checkpoint"].as_u64().unwrap_or(99) <= 2
        }),
        "step-back must restore from periodic slice checkpoint in <= checkpoint_interval steps: {rep_json}"
    );
    assert!(
        events
            .iter()
            .any(|e| e["action"] == "step_cause" && e["found"] == true),
        "step-cause must jump from receiver turn back to sender turn: {rep_json}"
    );
    let branches = rep_json["counterfactual_branches"]
        .as_array()
        .expect("counterfactual branches");
    let mutations: Vec<&str> = branches
        .iter()
        .map(|b| b["mutation"].as_str().expect("branch mutation"))
        .collect();
    assert_eq!(
        mutations.len(),
        2,
        "one result per requested branch: {rep_json}"
    );
    assert!(
        mutations[0].starts_with("drop_timers("),
        "the first branch must drop timers: {rep_json}"
    );
    assert_eq!(
        mutations[1], "permute_runnable_turns",
        "the second branch must permute runnable turns: {rep_json}"
    );
    for branch in branches {
        // Neither mutation removes the crash, so each branch still fails and
        // names why.
        assert_eq!(branch["failure_observed"], true, "{branch}");
        assert!(
            branch["failure_reason"].as_str().is_some_and(|reason| {
                reason.starts_with("uncaught_exception:{{replay_boom,bad_payload,30,\"\u{e9}\"},")
            }) && branch["turns_executed"].as_u64().is_some()
                && branch["trace_digest"]
                    .as_str()
                    .is_some_and(|d| d.starts_with("0x")),
            "each branch must report its failing verdict with a reason and evidence: {branch}"
        );
    }

    // 4. Verify DAP `"supportsStepBack": true` and `"stepBack"` over stdio framing:
    let dap_requests = [
        json!({ "seq": 1, "type": "request", "command": "initialize", "arguments": {} }),
        json!({
            "seq": 2,
            "type": "request",
            "command": "launch",
            "arguments": {
                "beamPath": tmp.path().to_str().unwrap(),
                "module": "wave_f_replay_mod",
                "function": "dap_stepping_entry"
            }
        }),
        json!({
            "seq": 3,
            "type": "request",
            "command": "setBreakpoints",
            "arguments": {
                "source": { "name": "wave_f_replay_mod.erl" },
                "breakpoints": [{ "line": 48 }]
            }
        }),
        json!({ "seq": 4, "type": "request", "command": "configurationDone", "arguments": {} }),
        json!({ "seq": 5, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 6, "type": "request", "command": "stepBack", "arguments": {} }),
        json!({ "seq": 7, "type": "request", "command": "stackTrace", "arguments": { "threadId": 1 } }),
        json!({ "seq": 8, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 9, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 10, "type": "request", "command": "disconnect", "arguments": {} }),
    ];
    let mut stdin_payload = Vec::new();
    for req in &dap_requests {
        let body = serde_json::to_vec(req).unwrap();
        stdin_payload
            .extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        stdin_payload.extend_from_slice(&body);
    }
    let dap_out = cargo_bin_cmd!("dreamvm")
        .args(["debug", "dap", "--stdio"])
        .write_stdin(stdin_payload)
        .output()
        .expect("debug dap");
    assert!(
        dap_out.status.success(),
        "dap stderr: {}",
        String::from_utf8_lossy(&dap_out.stderr)
    );
    let dap_frames = read_all_frames(&dap_out.stdout);
    assert!(
        dap_frames
            .iter()
            .any(|f| { f["command"] == "initialize" && f["body"]["supportsStepBack"] == true }),
        "DAP initialize must advertise supportsStepBack: {dap_frames:?}"
    );
    assert!(
        dap_frames
            .iter()
            .any(|f| f["command"] == "stepBack" && f["success"] == true),
        "DAP stepBack must succeed via ActorSliceCheckpoint restore: {dap_frames:?}"
    );
    let bp_stops = dap_frames
        .iter()
        .filter(|f| f["event"] == "stopped" && f["body"]["reason"] == "breakpoint")
        .count();
    assert_eq!(
        bp_stops, 3,
        "continue after in-place stepBack must thaw checkpoint-restored suspension and hit second breakpoint again: {dap_frames:?}"
    );
    let cont_after_step_back_idx = dap_frames
        .iter()
        .position(|f| f["type"] == "response" && f["request_seq"] == 8)
        .expect("continue response for seq 8");
    assert_eq!(
        dap_frames[cont_after_step_back_idx + 1]["event"],
        "stopped",
        "frame right after post-stepBack continue must be stopped (not terminated): {dap_frames:?}"
    );
    assert_eq!(
        dap_frames[cont_after_step_back_idx + 1]["body"]["reason"],
        "breakpoint",
        "post-stepBack continue must stop on breakpoint: {dap_frames:?}"
    );

    // 5. Verify DAP replay-from-launch fallback over intermediate breakpoints when world_state_fingerprint changes:
    let fallback_requests = [
        json!({ "seq": 1, "type": "request", "command": "initialize", "arguments": {} }),
        json!({
            "seq": 2,
            "type": "request",
            "command": "launch",
            "arguments": {
                "beamPath": tmp.path().to_str().unwrap(),
                "module": "wave_f_replay_mod",
                "function": "dap_spawning_entry"
            }
        }),
        json!({
            "seq": 3,
            "type": "request",
            "command": "setBreakpoints",
            "arguments": {
                "source": { "name": "wave_f_replay_mod.erl" },
                "breakpoints": [{ "line": 48 }]
            }
        }),
        json!({ "seq": 4, "type": "request", "command": "configurationDone", "arguments": {} }),
        json!({ "seq": 5, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 6, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 7, "type": "request", "command": "stepBack", "arguments": {} }),
        json!({ "seq": 8, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 9, "type": "request", "command": "continue", "arguments": {} }),
        json!({ "seq": 10, "type": "request", "command": "disconnect", "arguments": {} }),
    ];
    let mut fb_stdin = Vec::new();
    for req in &fallback_requests {
        let body = serde_json::to_vec(req).unwrap();
        fb_stdin.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        fb_stdin.extend_from_slice(&body);
    }
    let fb_out = cargo_bin_cmd!("dreamvm")
        .args(["debug", "dap", "--stdio"])
        .write_stdin(fb_stdin)
        .output()
        .expect("debug dap fallback");
    assert!(
        fb_out.status.success(),
        "dap fallback stderr: {}",
        String::from_utf8_lossy(&fb_out.stderr)
    );
    let fb_frames = read_all_frames(&fb_out.stdout);
    assert!(
        fb_frames
            .iter()
            .any(|f| f["type"] == "response" && f["request_seq"] == 7 && f["success"] == true),
        "the fallback stepBack (seq 7) must report success: {fb_frames:?}"
    );
    let fb_bp_stops = fb_frames
        .iter()
        .filter(|f| f["event"] == "stopped" && f["body"]["reason"] == "breakpoint")
        .count();
    assert_eq!(
        fb_bp_stops, 4,
        "replay-from-launch fallback must thaw intermediate BP #1, land on BP #2, and hit BP #3 on continue: {fb_frames:?}"
    );
    let fb_term_resp_idx = fb_frames
        .iter()
        .position(|f| f["type"] == "response" && f["request_seq"] == 9)
        .expect("final continue response for seq 9");
    assert_eq!(
        fb_frames[fb_term_resp_idx + 1]["event"],
        "terminated",
        "second continue after fallback stepBack to BP #2 must terminate after BP #3 (proving fallback did not stall on BP #1): {fb_frames:?}"
    );
}

/// Every DAP frame in `stdout`. Whenever unread bytes remain a complete frame
/// must follow: a read error or a trailing partial header or body fails the
/// test instead of ending the capture early.
fn read_all_frames(stdout: &[u8]) -> Vec<Value> {
    let mut reader = Cursor::new(stdout);
    let mut frames = Vec::new();
    while (reader.position() as usize) < stdout.len() {
        match read_framed_json(&mut reader) {
            Ok(Some(frame)) => frames.push(frame),
            Ok(None) => panic!(
                "DAP capture has trailing bytes without a complete frame after {} frames",
                frames.len()
            ),
            Err(e) => panic!(
                "DAP capture ended in a read error after {} frames: {e}",
                frames.len()
            ),
        }
    }
    frames
}

fn read_framed_json(cursor: &mut Cursor<&[u8]>) -> std::io::Result<Option<Value>> {
    use std::io::{BufRead, Read};
    let mut len_opt = None;
    let mut line = String::new();
    loop {
        line.clear();
        if cursor.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let t = line.trim();
        if t.is_empty() {
            break;
        }
        if let Some(rest) = t.strip_prefix("Content-Length:") {
            len_opt = rest.trim().parse::<usize>().ok();
        }
    }
    let Some(len) = len_opt else {
        return Ok(None);
    };
    let mut buf = vec![0u8; len];
    cursor.read_exact(&mut buf)?;
    Ok(Some(serde_json::from_slice(&buf).unwrap()))
}

fn git_in(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Dream Test")
        .env("GIT_AUTHOR_EMAIL", "test@dream.local")
        .env("GIT_COMMITTER_NAME", "Dream Test")
        .env("GIT_COMMITTER_EMAIL", "test@dream.local")
        .stdin(Stdio::null())
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn bisect_binary_searches_git_history_handles_125_skip_and_reports_surface_divergence() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario_dir = tmp.path().join("scen");
    let beam_path = compile_erl_to_dir(REPLAY_BISECT_ERL, "wave_f_replay_mod", &scenario_dir);
    let _ = beam_path;

    // Generate a valid `.sim.cbor` artifact via `dreamvm test --sim`:
    let scenario_path = tmp.path().join("repro.sim.cbor");
    let producer = cargo_bin_cmd!("dreamvm")
        .args([
            "test",
            "--sim",
            "--nodes",
            "1",
            "--schedulers",
            "1",
            "--pa",
            scenario_dir.to_str().unwrap(),
            "--module",
            "wave_f_replay_mod",
            "--function",
            "sim_entry",
            "--out-reproducer",
            scenario_path.to_str().unwrap(),
        ])
        .output()
        .expect("create repro.sim.cbor");
    assert_eq!(
        producer.status.code(),
        Some(1),
        "the failing workload must report its counterexample with exit 1: {}",
        String::from_utf8_lossy(&producer.stderr)
    );
    assert!(scenario_path.is_file());

    // Build a 6-commit temporary git repository:
    // c0: good ("ok")
    // c1: good ("ok")
    // c2: broken build ("skip" -> 125)
    // c3: FIRST BAD ("bug" -> 1)
    // c4: bad ("bug" -> 1)
    // c5: bad ("bug" -> 1)
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    git_in(&repo, &["init", "-b", "main"]);

    let mut shas = Vec::new();
    for (idx, state) in ["ok", "ok", "build_err", "bug", "bug", "bug"]
        .iter()
        .enumerate()
    {
        std::fs::write(repo.join("state.txt"), format!("{state}\n")).expect("write state");
        std::fs::write(repo.join("seq.txt"), format!("{idx}\n")).expect("write seq");
        git_in(&repo, &["add", "state.txt", "seq.txt"]);
        git_in(&repo, &["commit", "-m", &format!("commit-{idx}-{state}")]);
        shas.push(git_in(&repo, &["rev-parse", "HEAD"]));
    }

    let probe_script = concat!(
        "v=$(cat state.txt); ",
        "if [ \"$v\" = \"ok\" ]; then exit 0; ",
        "elif [ \"$v\" = \"build_err\" ]; then exit 125; ",
        "elif [ \"$v\" = \"diverged\" ]; then echo scenario_surface_diverged; exit 126; ",
        "else exit 1; fi"
    );

    let bisect_out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "bisect",
            "--scenario",
            scenario_path.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--good",
            &shas[0],
            "--bad",
            &shas[5],
            "--command",
            probe_script,
            "--json",
        ])
        .output()
        .expect("dreamvm debug bisect");
    assert!(
        bisect_out.status.success(),
        "bisect stderr: {}",
        String::from_utf8_lossy(&bisect_out.stderr)
    );
    let bj: Value = serde_json::from_slice(&bisect_out.stdout).expect("bisect json");
    assert_eq!(bj["status"], "found_with_skips");
    assert_eq!(
        bj["first_testable_bad_commit"].as_str().unwrap(),
        shas[3].as_str(),
        "expected commit-3-bug as first testable bad commit (commit-2-build_err exits 125): {bj}"
    );
    assert!(
        bj["first_bad_commit"].is_null(),
        "an untestable commit precedes the first testable bad one, so the first bad commit is unknown: {bj}"
    );
    assert!(
        bj["skipped_commits"]
            .as_array()
            .expect("skipped commits")
            .iter()
            .any(|c| c == shas[2].as_str()),
        "the build-error commit must be reported as skipped: {bj}"
    );

    // Now append a commit where the scenario input surface diverged (`126` / `scenario_surface_diverged`)
    // and verify `dreamvm debug bisect` reports `"scenario input surface diverged at <commit>"` cleanly!
    std::fs::write(repo.join("state.txt"), "diverged\n").expect("write diverged");
    git_in(&repo, &["add", "state.txt"]);
    git_in(&repo, &["commit", "-m", "commit-6-diverged"]);
    let sha_diverged = git_in(&repo, &["rev-parse", "HEAD"]);

    let div_out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "bisect",
            "--scenario",
            scenario_path.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--good",
            &shas[0],
            "--bad",
            &sha_diverged,
            "--command",
            probe_script,
            "--json",
        ])
        .output()
        .expect("dreamvm debug bisect diverged");
    assert_eq!(div_out.status.code(), Some(2));
    let dj: Value = serde_json::from_slice(&div_out.stdout).expect("diverged json");
    assert_eq!(dj["status"], "surface_diverged");
    assert!(
        dj["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!(
                "scenario input surface diverged at {sha_diverged}"
            )),
        "expected explicit divergence message: {dj}"
    );
}

fn make_repro(tmp: &Path) -> std::path::PathBuf {
    make_repro_from(tmp, REPLAY_BISECT_ERL)
}

/// Records the failing `wave_f_replay_mod:sim_entry` workload defined by `erl_src`.
fn make_repro_from(tmp: &Path, erl_src: &str) -> std::path::PathBuf {
    let scenario_dir = tmp.join("scen");
    compile_erl_to_dir(erl_src, "wave_f_replay_mod", &scenario_dir);
    let scenario_path = tmp.join("repro.sim.cbor");
    let producer = cargo_bin_cmd!("dreamvm")
        .args([
            "test",
            "--sim",
            "--nodes",
            "1",
            "--schedulers",
            "1",
            "--pa",
            scenario_dir.to_str().unwrap(),
            "--module",
            "wave_f_replay_mod",
            "--function",
            "sim_entry",
            "--out-reproducer",
            scenario_path.to_str().unwrap(),
        ])
        .output()
        .expect("create repro.sim.cbor");
    assert_eq!(
        producer.status.code(),
        Some(1),
        "the failing workload must report its counterexample with exit 1: {}",
        String::from_utf8_lossy(&producer.stderr)
    );
    assert!(scenario_path.is_file());
    scenario_path
}

fn commit_state(repo: &Path, state: &str) -> String {
    std::fs::write(repo.join("state.txt"), format!("{state}\n")).expect("write state");
    git_in(repo, &["add", "state.txt"]);
    git_in(
        repo,
        &["commit", "--allow-empty", "-m", &format!("state {state}")],
    );
    git_in(repo, &["rev-parse", "HEAD"])
}

const STATE_PROBE: &str = concat!(
    "v=$(cat state.txt); ",
    "case $v in ",
    "ok) echo scenario_surface_diverged; exit 0;; ",
    "build_err) exit 125;; ",
    "kill) kill -KILL $$;; ",
    "*) echo boom >&2; exit 1;; esac"
);

fn run_bisect(scenario: &Path, repo: &Path, good: &str, bad: &str) -> std::process::Output {
    cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "bisect",
            "--scenario",
            scenario.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--good",
            good,
            "--bad",
            bad,
            "--command",
            STATE_PROBE,
            "--json",
        ])
        .output()
        .expect("dreamvm debug bisect")
}

/// A commit whose `ebin` input directory does not exist is a changed input
/// surface, not a skipped build.
#[test]
fn bisect_reports_surface_divergence_when_a_commit_has_no_ebin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let good_beam = compile_erl_to_dir(
        "-module(wave_f_replay_mod).\n-export([sim_entry/0]).\nsim_entry() -> ok.\n",
        "wave_f_replay_mod",
        &tmp.path().join("good-build"),
    );
    let bad_beam = tmp.path().join("scen").join("wave_f_replay_mod.beam");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("ebin")).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    std::fs::copy(&good_beam, repo.join("ebin/wave_f_replay_mod.beam")).unwrap();
    git_in(&repo, &["add", "ebin"]);
    git_in(&repo, &["commit", "-m", "good build"]);
    let good = git_in(&repo, &["rev-parse", "HEAD"]);
    git_in(&repo, &["rm", "-r", "-q", "ebin"]);
    git_in(&repo, &["commit", "-m", "no build output"]);
    let middle = git_in(&repo, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(repo.join("ebin")).unwrap();
    std::fs::copy(&bad_beam, repo.join("ebin/wave_f_replay_mod.beam")).unwrap();
    git_in(&repo, &["add", "ebin"]);
    git_in(&repo, &["commit", "-m", "bad build"]);
    let bad = git_in(&repo, &["rev-parse", "HEAD"]);

    let out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "bisect",
            "--scenario",
            scenario.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--good",
            &good,
            "--bad",
            &bad,
            "--pa",
            "ebin",
            "--json",
        ])
        .output()
        .expect("dreamvm debug bisect");
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let j: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(j["status"], "surface_diverged", "{j}");
    assert!(
        j["message"].as_str().unwrap().contains(&middle),
        "the divergence must name the commit without ebin: {j}"
    );
}

#[test]
fn bisect_verdicts_come_from_exit_status_and_signals_are_skips() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    // `ok` prints the surface-divergence phrase but exits 0, so it is still good.
    let shas: Vec<String> = ["ok", "kill", "bug", "bug"]
        .iter()
        .map(|s| commit_state(&repo, s))
        .collect();
    let out = run_bisect(&scenario, &repo, &shas[0], &shas[3]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(j["status"], "found_with_skips");
    assert_eq!(j["first_testable_bad_commit"], shas[2].as_str());
    assert!(j["first_bad_commit"].is_null());
    assert_eq!(j["skipped_commits"][0], shas[1].as_str());
    assert_eq!(
        j["failure_reason"], "boom",
        "the reason must come from stderr when stdout is empty: {j}"
    );
}

#[test]
fn bisect_refuses_untestable_good_endpoint_and_merge_ranges() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    let c0 = commit_state(&repo, "build_err");
    let c1 = commit_state(&repo, "bug");
    let out = run_bisect(&scenario, &repo, &c0, &c1);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--good commit") && err.contains("could not be tested"),
        "stderr: {err}"
    );

    git_in(&repo, &["checkout", "-b", "side", &c0]);
    std::fs::write(repo.join("side.txt"), "side\n").unwrap();
    git_in(&repo, &["add", "side.txt"]);
    git_in(&repo, &["commit", "-m", "side work"]);
    git_in(&repo, &["checkout", "main"]);
    git_in(&repo, &["merge", "--no-ff", "-m", "merge side", "side"]);
    let merged = git_in(&repo, &["rev-parse", "HEAD"]);
    let out = run_bisect(&scenario, &repo, &c0, &merged);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("merge commit"), "stderr: {err}");
}

#[test]
fn bisect_removes_probe_created_repositories_between_revisions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    let shas: Vec<String> = ["ok", "ok", "bug"]
        .iter()
        .map(|s| commit_state(&repo, s))
        .collect();
    // The first probe creates a nested repository; any later probe that still sees it fails.
    let probe = concat!(
        "if [ -e nested ]; then echo leaked >&2; exit 1; fi; ",
        "git init -q nested; ",
        "case $(cat state.txt) in bug) exit 1;; *) exit 0;; esac"
    );
    let out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "bisect",
            "--scenario",
            scenario.to_str().unwrap(),
            "--repo",
            repo.to_str().unwrap(),
            "--good",
            &shas[0],
            "--bad",
            &shas[2],
            "--command",
            probe,
            "--json",
        ])
        .output()
        .expect("bisect");
    assert!(
        out.status.success(),
        "a probe-created repository leaked into the next revision: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn bisect_unregisters_its_worktree_when_worktree_add_fails() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    let c0 = commit_state(&repo, "ok");
    let c1 = commit_state(&repo, "bug");
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = run_bisect(&scenario, &repo, &c0, &c1);
    assert!(!out.status.success());
    let listing = git_in(&repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        listing.matches("worktree ").count(),
        1,
        "the failed bisect worktree must be unregistered: {listing}"
    );
}

#[test]
fn multinode_step_cause_across_simulated_nodes_and_counterfactual_heal() {
    use dreamvm_host_runtime::logging::sim_reproducer::{
        SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry,
        write_sim_reproducer,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let _beam_path = compile_erl_to_dir(REPLAY_BISECT_ERL, "wave_f_replay_mod", tmp.path());

    let art = SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario: "wave_f_replay_mod:multinode_entry".to_owned(),
        master_seed: 0x51A0_F00D,
        nodes: vec!["node_a@sim".to_owned(), "node_b@sim".to_owned()],
        schedulers_per_node: 1,
        reduction_budget: 1_000,
        max_turns: 20,
        burst_turns: 1,
        original_fault_count: 1,
        faults: vec![SimFaultEntry {
            step: 2,
            kind: "partition".to_owned(),
            node_a: "node_a@sim".to_owned(),
            node_b: "node_b@sim".to_owned(),
            param: 0,
            detail: String::new(),
        }],
        failure_reason: "multinode_partition_timeout".to_owned(),
        trace_digest: 0,
        schedule_switches: 0,
        virtual_ms: 100,
        causal_steps: Vec::new(),
    };

    let scenario_path = tmp.path().join("multinode.sim.cbor");
    let mut cbor = Vec::new();
    write_sim_reproducer(&art, &mut cbor).expect("encode scenario");
    std::fs::write(&scenario_path, &cbor).expect("write scenario");

    let replay_out = cargo_bin_cmd!("dreamvm")
        .args([
            "debug",
            "replay",
            scenario_path.to_str().unwrap(),
            "--pa",
            tmp.path().to_str().unwrap(),
            "--turn",
            "3",
            "--command",
            "step-cause; goto 3; branch heal; branch permute",
            "--json",
        ])
        .output()
        .expect("multinode debug replay");
    assert!(
        replay_out.status.success(),
        "multinode replay stderr: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let rj: Value = serde_json::from_slice(&replay_out.stdout).expect("json");
    let events = rj["events"].as_array().expect("events");

    // 1. `step-cause` at turn 3 (where `node_a@sim` received `{peer_ack, 'node_b@sim', 1}`)
    //    jumps backward across simulated nodes to `send_node == "node_b@sim"`!
    assert!(
        events.iter().any(|e| {
            e["action"] == "step_cause"
                && e["found"] == true
                && e["recv_node"] == "node_a@sim"
                && e["send_node"] == "node_b@sim"
        }),
        "expected cross-node step-cause from node_a@sim back to node_b@sim: {rj}"
    );

    // 2. Counterfactual `branch heal` at turn 3 heals the partition so the retry succeeds
    //    (`failure_observed == false`), whereas `branch permute` under the active partition
    //    still fails (`failure_observed == true`)!
    assert!(
        events.iter().any(|e| {
            e["action"] == "branch"
                && e["mutation"] == "heal_network()"
                && e["failure_observed"] == false
        }),
        "expected counterfactual heal_network() to resolve the partition timeout: {rj}"
    );
    assert!(
        events.iter().any(|e| {
            e["action"] == "branch"
                && e["mutation"] == "permute_runnable_turns"
                && e["failure_observed"] == true
        }),
        "expected counterfactual permute under unhealed partition to still fail: {rj}"
    );
}

#[test]
fn selective_receive_step_cause_jumps_to_matched_sender_and_step_back_preserves_old_refc_bins() {
    use dreamvm_core_exec::sim_replay::{ReplayScenarioConfig, SimReplayEngine};
    use dreamvm_host_runtime::logging::sim_reproducer::{
        SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, write_sim_reproducer,
    };

    const SELECTIVE_ERL: &str = r#"-module(wave_f_selective_mod).
-export([
    selective_entry/0,
    sender_a_ignored/1,
    sender_b_matched/1,
    oldspace_bin_entry/0
]).

sender_a_ignored(Target) ->
    Target ! {ignored_noise, self(), 111}.

sender_b_matched(Target) ->
    _ = erlang:send_after(5, self(), go_b),
    receive
        go_b ->
            Target ! {matched_target, self(), 222}
    end.

selective_entry() ->
    _A = spawn(?MODULE, sender_a_ignored, [self()]),
    B = spawn(?MODULE, sender_b_matched, [self()]),
    _ = erlang:send_after(15, self(), scan_now),
    receive
        scan_now ->
            %% `{ignored_noise, A, 111}` is ahead of `{matched_target, B, 222}` in the mailbox!
            receive
                {matched_target, SenderPid, 222} when SenderPid =:= B ->
                    erlang:error({selective_matched, SenderPid})
            end
    end.

oldspace_bin_entry() ->
    Big = erlang:iolist_to_binary(lists:duplicate_256(256, [])),
    erlang:garbage_collect(),
    erlang:garbage_collect(),
    oldspace_loop(Big, 8).

oldspace_loop(Big, 0) ->
    256 = byte_size(Big),
    <<16#7E, _/binary>> = Big,
    ok;
oldspace_loop(Big, K) ->
    true = erlang:yield(),
    %% Allocate young churn to trigger minor collections without touching Big in Young:
    _Churn = build_churn(96, []),
    256 = byte_size(Big),
    oldspace_loop(Big, K - 1).

lists_dup(0, Acc) -> Acc;
lists_dup(N, Acc) -> lists_dup(N - 1, [16#7E | Acc]).

build_churn(0, Acc) -> Acc;
build_churn(N, Acc) -> build_churn(N - 1, [{N, N + 1, N + 2} | Acc]).
"#;
    let erl_fixed = SELECTIVE_ERL.replace("lists:duplicate_256(256, [])", "lists_dup(256, [])");

    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_path = compile_erl_to_dir(&erl_fixed, "wave_f_selective_mod", tmp.path());
    let beam_bytes = std::fs::read(&beam_path).expect("read beam");

    // 1. Selective receive `step-cause` must jump to Process B (`sender_b_matched`), NOT Process A!
    let art = SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario: "wave_f_selective_mod:selective_entry".to_owned(),
        master_seed: 0x5E1E_C717,
        nodes: vec!["node_a@sim".to_owned()],
        schedulers_per_node: 1,
        reduction_budget: 1_000,
        max_turns: 20,
        burst_turns: 1,
        original_fault_count: 0,
        faults: Vec::new(),
        failure_reason: "selective_matched".to_owned(),
        trace_digest: 0,
        schedule_switches: 0,
        virtual_ms: 15,
        causal_steps: Vec::new(),
    };
    let scen_path = tmp.path().join("selective.sim.cbor");
    let mut cbor = Vec::new();
    write_sim_reproducer(&art, &mut cbor).expect("encode");
    std::fs::write(&scen_path, &cbor).expect("write");

    let mut cfg = ReplayScenarioConfig::new(art, vec![beam_bytes.clone()]);
    cfg.checkpoint_interval = 2;
    let mut engine = SimReplayEngine::new(cfg).expect("init engine");
    let _ = engine.goto_turn(20).expect("goto crash");
    let inc = engine.cluster.nodes[0]
        .dir
        .incidents
        .recent()
        .pop()
        .expect("selective_entry crashed");

    let jump = engine
        .step_cause(Some(inc.crashed_pid))
        .expect("step_cause ok")
        .expect("found happens-before sender");
    let sender_mfa_at_send = engine
        .recorded_turns()
        .get(jump.send_turn - 1)
        .and_then(|r| r.mfa.clone())
        .unwrap_or_default();
    assert!(
        sender_mfa_at_send.contains("sender_b_matched"),
        "step_cause must jump to Process B (`sender_b_matched`), NOT Process A (`sender_a_ignored`)! Got turn={} pid={:?} mfa={sender_mfa_at_send}",
        jump.send_turn,
        jump.sender_pid
    );
    assert!(
        inc.exit_reason
            .contains(&dreamvm_core_exec::snapshot_cbor::format_pid_for_dump(
                jump.sender_pid
            )),
        "jump.sender_pid must match the exact Process B PID carried inside `{{selective_matched, B}}`: reason={}",
        inc.exit_reason
    );

    // 2. In-place `step_back` over an actor with an `OldSpace`-promoted 256-byte `RefcBin`
    //    must keep `in_old = true` across subsequent minor GCs and complete cleanly with `ok`!
    let bin_art = SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario: "wave_f_selective_mod:oldspace_bin_entry".to_owned(),
        master_seed: 0x01D5_B145,
        nodes: vec!["node_a@sim".to_owned()],
        schedulers_per_node: 1,
        reduction_budget: 1_000,
        max_turns: 30,
        burst_turns: 1,
        original_fault_count: 0,
        faults: Vec::new(),
        failure_reason: String::new(),
        trace_digest: 0,
        schedule_switches: 0,
        virtual_ms: 0,
        causal_steps: Vec::new(),
    };
    let mut bin_cfg = ReplayScenarioConfig::new(bin_art, vec![beam_bytes]);
    bin_cfg.checkpoint_interval = 2;
    let mut bin_engine = SimReplayEngine::new(bin_cfg).expect("init bin engine");
    let root_pid = bin_engine
        .inspect_turn(None)
        .expect("inspect the initial turn")
        .focus_pid;
    let _ = bin_engine.goto_turn(6).expect("advance to turn 6");
    let rewound = bin_engine.step_back(3).expect("step back 3 to turn 3");
    assert_eq!(rewound, 3);
    assert!(
        bin_engine.last_replay_steps() <= 2,
        "expected fast in-place slice checkpoint restore (<= 2 steps), got {}",
        bin_engine.last_replay_steps()
    );
    let reached = bin_engine.goto_turn(30).expect("replay to completion");
    assert!(
        reached > 6,
        "forward replay must pass the rewind point: reached {reached}"
    );
    let root = root_pid.expect("the replay must start with the root in focus");
    let record = bin_engine.cluster.nodes[0]
        .completed_record(root)
        .expect("the root must complete after rewind and forward replay");
    assert!(
        record.uncaught_exception.is_none()
            && matches!(
                &record.normal_return,
                Some(DetachedTerm::Immediate(w)) if *w == dreamvm_core_word::RawWord::atom(dreamvm_core_word::ATOM_OK)
            ),
        "the root must return ok: {record:?}"
    );
    assert_eq!(
        bin_engine.evaluate_failure_reason(),
        None,
        "OldSpace RefcBin must survive Minor GC after in-place checkpoint restore!"
    );
}

fn replay_cmd(scenario: &Path, tmp: &Path) -> assert_cmd::Command {
    let mut cmd = cargo_bin_cmd!("dreamvm");
    cmd.args(["debug", "replay"])
        .arg(scenario)
        .arg("--pa")
        .arg(tmp.join("scen"))
        .arg("--json");
    cmd
}

fn replay_std_cmd(scenario: &Path, tmp: &Path) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("dreamvm"));
    cmd.args(["debug", "replay"])
        .arg(scenario)
        .arg("--pa")
        .arg(tmp.join("scen"))
        .arg("--json");
    cmd
}

/// An explicit `--turn` the replay cannot reach is an error; the default target
/// (the scenario's turn budget) may be unreachable because the scenario finished.
#[test]
fn debug_replay_rejects_an_unreachable_initial_turn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let ok = replay_cmd(&scenario, tmp.path()).output().unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let mut cmd = replay_std_cmd(&scenario, tmp.path());
    cmd.args(["--turn", "1000000"]);
    let out = output_bounded(&mut cmd, std::time::Duration::from_secs(45));
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("stopped at turn")
            && stderr.contains("requested turn 1000000")
            && stderr.contains("went quiescent"),
        "{stderr}"
    );
}

/// A replay that runs out of idle clock advances before the cluster goes quiet is not
/// quiescent, and the diagnostic must not say it has no work left.
#[test]
fn debug_replay_distinguishes_idle_limit_from_quiescence() {
    // The root arms far more timers than one replay step may wait on, addressed to a name
    // nobody registered, then crashes: none of them ever yields runnable work.
    let erl = "-module(wave_f_replay_mod).\n-export([sim_entry/0]).\n\
        sim_entry() ->\n\
            [erlang:send_after(N, nobody_home, tick) || N <- lists:seq(1, 600)],\n\
            erlang:error(boom).\n";
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro_from(tmp.path(), erl);

    let mut cmd = replay_std_cmd(&scenario, tmp.path());
    cmd.args(["--turn", "1000000"]);
    let out = output_bounded(&mut cmd, std::time::Duration::from_secs(45));
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("idle clock advances")
            && !stderr.contains("quiescent")
            && !stderr.contains("no schedulable work"),
        "{stderr}"
    );
}

/// A scripted command that fails after earlier ones ran still reports their results.
#[test]
fn debug_replay_keeps_earlier_command_results_after_a_later_command_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let out = replay_cmd(&scenario, tmp.path())
        .args(["--command", "goto 1; inspect; bogus; goto 2"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "usage exit");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown replay command"));
    let summary: Value = serde_json::from_slice(&out.stdout).expect("partial summary on stdout");
    let actions: Vec<&str> = summary["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["goto", "inspect"], "{summary}");
    assert!(
        summary["error"].as_str().unwrap().contains("bogus"),
        "{summary}"
    );
}

/// An unreadable stdin line is an input failure, not a clean end of the session.
#[test]
fn debug_replay_interactive_input_failure_is_not_a_clean_exit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let clean = replay_cmd(&scenario, tmp.path())
        .arg("--interactive")
        .write_stdin("inspect\nquit\n")
        .output()
        .unwrap();
    assert!(clean.status.success());

    let out = replay_cmd(&scenario, tmp.path())
        .arg("--interactive")
        .write_stdin(&b"inspect\n\xff\xfe\n"[..])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "internal-error exit");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot read interactive input"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const SIM_ENTRY_OK: &str =
    "-module(wave_f_replay_mod).\n-export([sim_entry/0]).\nsim_entry() -> ok.\n";
const SIM_ENTRY_FAILS: &str =
    "-module(wave_f_replay_mod).\n-export([sim_entry/0]).\nsim_entry() -> erlang:error(boom).\n";
const SIM_ENTRY_PARKS: &str = "-module(wave_f_replay_mod).\n-export([sim_entry/0]).\n\
     sim_entry() -> receive never_sent -> ok end.\n";

fn commit_file(repo: &Path, rel: &str, bytes: &[u8], message: &str) -> String {
    let path = repo.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    git_in(repo, &["add", rel]);
    git_in(repo, &["commit", "-m", message]);
    git_in(repo, &["rev-parse", "HEAD"])
}

fn builtin_bisect(
    scenario: &Path,
    repo: &Path,
    good: &str,
    bad: &str,
    pa: &str,
) -> std::process::Output {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("dreamvm"));
    cmd.args(["debug", "bisect", "--scenario"])
        .arg(scenario)
        .arg("--repo")
        .arg(repo)
        .args(["--good", good, "--bad", bad, "--pa", pa, "--json"]);
    output_bounded(&mut cmd, std::time::Duration::from_secs(45))
}

/// An explicit `.erl` path is compiled and only its output is replayed; the
/// source text itself is not handed to the BEAM loader.
#[test]
fn bisect_compiles_explicit_erlang_sources_instead_of_loading_them_as_beam() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    let src = "src/wave_f_replay_mod.erl";
    let good = commit_file(&repo, src, SIM_ENTRY_OK.as_bytes(), "good source");
    let bad = commit_file(&repo, src, SIM_ENTRY_FAILS.as_bytes(), "bad source");

    let out = builtin_bisect(&scenario, &repo, &good, &bad, src);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let j: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(j["status"], "found", "{j}");
    assert_eq!(j["first_bad_commit"], bad.as_str());
    assert!(
        j["failure_reason"].as_str().unwrap().contains("boom"),
        "{j}"
    );
}

/// A replay whose entry process never finishes found no failure but proved nothing:
/// it is not a `good` verdict.
#[test]
fn bisect_does_not_call_an_unfinished_replay_good() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let scenario = make_repro(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo, &["init", "-b", "main"]);
    let src = "src/wave_f_replay_mod.erl";
    let finished = commit_file(&repo, src, SIM_ENTRY_OK.as_bytes(), "finishes");
    let parked = commit_file(&repo, src, SIM_ENTRY_PARKS.as_bytes(), "parks");
    let bad = commit_file(&repo, src, SIM_ENTRY_FAILS.as_bytes(), "fails");

    // The finished revision is a real good endpoint.
    let out = builtin_bisect(&scenario, &repo, &finished, &bad, src);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A revision that merely parks is untestable as `--good`.
    let out = builtin_bisect(&scenario, &repo, &parked, &bad, src);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could not be tested") && stderr.contains("did not complete"),
        "{stderr}"
    );
}

/// A revision that drops the entry module, or its `/0` export while the module stays,
/// changed the scenario's input surface; it is not a skipped probe.
#[test]
fn bisect_reports_surface_divergence_when_the_entry_is_missing() {
    let other = "-module(other_mod).\n-export([run/0]).\nrun() -> ok.\n";
    let wrong_arity = "-module(wave_f_replay_mod).\n-export([sim_entry/1]).\nsim_entry(_) -> ok.\n";
    // (file kept at the middle revision, its source, whether the entry module file is removed)
    let cases = [
        ("src/other_mod.erl", other, true),
        ("src/wave_f_replay_mod.erl", wrong_arity, false),
    ];
    for (file, source, remove_entry_module) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let scenario = make_repro(tmp.path());
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-b", "main"]);
        let entry = "src/wave_f_replay_mod.erl";
        let good = commit_file(&repo, entry, SIM_ENTRY_OK.as_bytes(), "good source");
        if remove_entry_module {
            git_in(&repo, &["rm", "-q", entry]);
        }
        let middle = commit_file(&repo, file, source.as_bytes(), "entry gone");
        let bad = commit_file(&repo, entry, SIM_ENTRY_FAILS.as_bytes(), "bad source");

        let out = builtin_bisect(&scenario, &repo, &good, &bad, "src");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{file}: stdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let j: Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(j["status"], "surface_diverged", "{file}: {j}");
        assert!(j["message"].as_str().unwrap().contains(&middle), "{j}");
    }
}
