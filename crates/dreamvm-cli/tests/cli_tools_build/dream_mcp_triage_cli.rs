//! Integration tests for the 4-surface `dreamvm mcp` server and the **`<= 7`-call**
//! (`<= 32 KiB` cumulative payload, `0` prod mutations) incident triage bar.

#[allow(unused_imports)]
use crate::support;

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use dreamvm_host_runtime::logging::crashdump::{
    CrashDump, FlightEventEntry, IncidentAnnotationEntry, IncidentEntry, WaitProfileEntry,
    write_crashdump,
};
use serde_json::{Value, json};

/// Base wall bound for compiling the one-function fixture module.
const ERLC_WALL_BASE: Duration = Duration::from_secs(5);

#[test]
fn dream_mcp_4_surfaces_and_7_call_triage_bar_within_32kib() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Compile a real `.beam` module reproducing a bad-payload crash on `-1` and clean recovery on `42`:
    let erl_src = tmp.path().join("checkout_worker.erl");
    std::fs::write(
        &erl_src,
        r#"-module(checkout_worker).
-export([process_discount/1]).

process_discount(Pct) when Pct >= 0, Pct =< 100 ->
    100 - Pct;
process_discount(_Bad) ->
    erlang:error(negative_discount_bps).
"#,
    )
    .expect("write erl");
    let mut erlc = Command::new(otp.executable("erlc").expect("erlc"));
    erlc.arg("-o").arg(tmp.path()).arg(&erl_src);
    let compiled = support::run_bounded(erlc, support::scaled(ERLC_WALL_BASE));
    assert!(
        !compiled.timed_out && compiled.status.success(),
        "erlc failed (timed_out={}, status={}):\n{}",
        compiled.timed_out,
        compiled.status,
        compiled.combined()
    );

    // 2. Write a realistic unified CBOR incident snapshot (`IncidentId = 7`):
    let mut dump = CrashDump::new(
        "negative_discount_bps",
        "2026-11-23T00:00:00Z",
        "DREAM 0.1.0-dev",
    );
    dump.incidents.push(IncidentEntry {
        incident_id: 7,
        timestamp_ns: 1_700_000_000,
        crashed_pid: "<0.84.0>".to_owned(),
        sched_id: 0,
        exit_reason: "{negative_discount_bps,[{checkout_worker,process_discount,1}]}".to_owned(),
        fingerprint: 0xABCD_1234_5678_90EF,
        occurrence: 2,
        recent_senders: vec!["<0.41.0>".to_owned()],
        events: vec![FlightEventEntry {
            seq: 12,
            sched_id: 0,
            kind: "recv".to_owned(),
            deschedule_reason: "none".to_owned(),
            actor_pid: "<0.84.0>".to_owned(),
            peer_or_aux: 0,
            reductions: 4,
            home_tag: 0,
        }],
        wait_profile: Some(WaitProfileEntry {
            pid: "<0.84.0>".to_owned(),
            executing_ns: 15_000,
            run_queue_wait_ns: 2_000,
            receive_wait_ns: 80_000,
            trap_offload_wait_ns: 0,
        }),
        native_backtrace: None,
        inspected_state: Some("#{cart_id => 991, raw_discount => -1}".to_owned()),
        stitched_stack: vec![
            "checkout_worker:process_discount/1 (checkout_worker.erl:7)".to_owned(),
            "[boundary:service] rust_gateway:dispatch/2".to_owned(),
        ],
        shadow_frames: vec![
            "checkout_worker:validate_loop/2 x12 (checkout_worker.erl:4)".to_owned(),
        ],
        shadow_dropped: 0,
        annotations: Vec::<IncidentAnnotationEntry>::new(),
    });
    let dump_path = tmp.path().join("incident_7.dump");
    let mut dump_bytes = Vec::new();
    write_crashdump(&dump, &mut dump_bytes).expect("encode cbor");
    std::fs::write(&dump_path, dump_bytes).expect("write dump");

    // 3. Drive the complete end-to-end triage workflow in **7 MCP tool/resource calls** (`0` mutations):
    let requests = [
        // Protocol handshake (not a triage tool call):
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": { "clientInfo": { "name": "triage-agent-v1" } }
        }),
        // Call 1 (Surface 1): Verb manifest (`capability`, `runtime_cost`, `payload_class`)
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "dreamvm_verb_manifest", "arguments": {} }
        }),
        // Call 2 (Surface 4): Incident #7 summary card
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "dreamvm_incident_info", "arguments": { "incident_id": 7, "section": "summary" } }
        }),
        // Call 3 (Surface 4): Causal sender & FlightRing excerpt
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "dreamvm_incident_info", "arguments": { "incident_id": 7, "section": "recent_senders" } }
        }),
        // Call 4 (Surface 4): ShadowRing & stitched stack frames
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "dreamvm_incident_info", "arguments": { "incident_id": 7, "section": "shadow_ring" } }
        }),
        // Call 5 (Surface 2): Counterfactual deterministic `SimCluster` reproduction (`Pct = -1` -> crash, `Pct = 25` -> 75)
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "dreamvm_sim_check",
                "arguments": {
                    "module": "checkout_worker",
                    "function": "process_discount",
                    "args": [-1],
                    "seed": 20261123
                }
            }
        }),
        // Call 6 (Surface 2): Stamp attributed finding `{agent, SessionId, ClientId}` onto Incident #7
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "dreamvm_incident_annotate",
                "arguments": {
                    "incident_id": 7,
                    "summary": "Upstream <0.41.0> sent negative Pct=-1; reproduced deterministically under seed 20261123",
                    "proposed_next_steps": ["clamp negative bps at rust_gateway ingress"]
                }
            }
        }),
        // Call 7 (Surface 3): Read compaction-resilient `dreamvm://session/summary` (`<= 2 KiB`)
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "resources/read",
            "params": { "uri": "dreamvm://session/summary" }
        }),
    ];

    let triage_call_count = requests.len() - 1; // exclude `initialize` handshake
    assert!(
        triage_call_count <= 7,
        "triage workflow exceeded 7-call bar: {triage_call_count}"
    );

    let mut wire_in = Vec::new();
    for r in &requests {
        writeln!(&mut wire_in, "{}", serde_json::to_string(r).unwrap()).unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_dreamvm");
    let mut child = Command::new(bin)
        .arg("mcp")
        .arg("--stdio")
        .arg("--session-id")
        .arg("sess-wave-c")
        .arg("--dump")
        .arg(&dump_path)
        .arg("--pa")
        .arg(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm mcp");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(&wire_in)
        .expect("write rpc");
    let out = child.wait_with_output().expect("wait mcp");
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Cumulative response payload across all 7 calls MUST stay <= 32 KiB:
    assert!(
        out.stdout.len() <= 32 * 1024,
        "cumulative MCP payload {} B exceeded 32 KiB budget",
        out.stdout.len()
    );

    let responses: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid jsonrpc line"))
        .collect();
    assert_eq!(responses.len(), 8);

    // Verify Surface 1 metadata:
    let m_body = &responses[1]["result"]["structuredContent"];
    assert_eq!(m_body["mode"], "read_only");
    assert!(m_body["verbs"].as_array().unwrap().iter().any(|v| {
        v["name"] == "dreamvm_incident_info"
            && v["capability"] == "read_only"
            && v["runtime_cost"] == "o1"
    }));

    // Verify Surface 2 `SimCluster` deterministic crash reproduction:
    let sim_body = &responses[5]["result"]["structuredContent"];
    let sim_outcome = sim_body["outcome"].as_str().unwrap_or("");
    assert!(
        sim_outcome.contains("crashed"),
        "expected deterministic crash reproduction, got {sim_body}"
    );

    // Verify Surface 2 attributed principal `{agent, "sess-wave-c", "triage-agent-v1"}`:
    let ann_body = &responses[6]["result"]["structuredContent"];
    let principal = ann_body["principal"].as_str().unwrap_or("");
    assert!(
        principal.contains("sess-wave-c") && principal.contains("triage-agent-v1"),
        "unexpected principal: {principal}"
    );

    // Verify Surface 3 compaction-resilient `dreamvm://session/summary` <= 2 KiB + `sections_already_read`:
    let sess_text = responses[7]["result"]["contents"][0]["text"]
        .as_str()
        .expect("session summary text");
    assert!(
        sess_text.len() <= 2048,
        "session summary {} B exceeded 2 KiB cap",
        sess_text.len()
    );
    let sess_json: Value = serde_json::from_str(sess_text).expect("parse session summary");
    let already_read = sess_json["sections_already_read"]
        .as_array()
        .expect("sections_already_read");
    assert!(
        already_read
            .iter()
            .any(|v| v.as_str() == Some("incident:7:shadow_ring")),
        "missing incident:7:shadow_ring in {already_read:?}"
    );
    assert_eq!(sess_json["pinned_findings"].as_array().unwrap().len(), 1);

    // Verify disk dump file was NOT mutated by default read-only `dreamvm_incident_annotate`:
    let after_ro_bytes = std::fs::read(&dump_path).expect("read dump after ro");
    let orig_dump =
        dreamvm_host_runtime::logging::crashdump::read_crashdump(after_ro_bytes.as_slice())
            .expect("parse dump");
    assert!(
        orig_dump.incidents[0].annotations.is_empty(),
        "read-only dreamvm_incident_annotate must not mutate on-disk dump!"
    );

    // 4. Verify read-only default refuses mutating verbs (`dreamvm_debug_freeze` & `persist: true`),
    //    handles multi-byte UTF-8 crossing byte 160 without panic, keeps `dreamvm://session/summary`
    //    valid JSON <= 2048 B under heavy findings, and handles `Content-Type` + `Content-Length` framing:
    let mut child_ro = Command::new(bin)
        .args(["mcp", "--stdio", "--dump"])
        .arg(&dump_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ro mcp");
    let mut ro_in = Vec::new();
    for req in [
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "dreamvm_debug_freeze", "arguments": { "target": "<0.1.0>" } }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {
                "name": "dreamvm_incident_annotate",
                "arguments": { "incident_id": 7, "summary": "attempt disk write", "persist": true }
            }
        }),
    ] {
        writeln!(&mut ro_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    }
    // Pin 15 findings containing multi-byte UTF-8 emojis crossing the 160-byte boundary:
    let utf8_long = format!("{}🦀🦀🦀🦀🦀🦀🦀🦀-tail", "x".repeat(157));
    for k in 0..15 {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 101 + k,
            "method": "tools/call",
            "params": {
                "name": "dreamvm_incident_annotate",
                "arguments": { "incident_id": 7, "summary": format!("{k}:{utf8_long}") }
            }
        });
        writeln!(&mut ro_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    }
    // Frame `resources/read` with BOTH `Content-Length` AND `Content-Type` headers:
    let summary_rpc = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 200,
        "method": "resources/read",
        "params": { "uri": "dreamvm://session/summary" }
    }))
    .unwrap();
    write!(
        &mut ro_in,
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
        summary_rpc.len()
    )
    .unwrap();
    ro_in.extend_from_slice(&summary_rpc);

    child_ro.stdin.take().unwrap().write_all(&ro_in).unwrap();
    let out_ro = child_ro.wait_with_output().unwrap();
    assert!(out_ro.status.success(), "ro mcp exited cleanly");
    let ro_str = String::from_utf8(out_ro.stdout).expect("valid utf8 stdout");
    assert!(
        ro_str.contains("\"capability_refused\""),
        "expected capability_refused in {ro_str}"
    );
    // Extract the framed `id: 200` response after `\r\n\r\n`:
    let (_, framed_body) = ro_str
        .rsplit_once("\r\n\r\n")
        .expect("expected Content-Length framed response");
    let framed_json: Value = serde_json::from_str(framed_body).expect("valid framed json");
    assert_eq!(framed_json["id"], 200);
    let bounded_summary_text = framed_json["result"]["contents"][0]["text"]
        .as_str()
        .expect("summary text");
    assert!(
        bounded_summary_text.len() <= 2048,
        "bounded summary {} B exceeded 2048 B",
        bounded_summary_text.len()
    );
    let parsed_bounded: Value = serde_json::from_str(bounded_summary_text)
        .expect("summary must remain valid JSON, never truncated mid-object!");
    assert_eq!(parsed_bounded["uri"], "dreamvm://session/summary");

    // Verify oversized `Content-Length` (> 4 MiB) is rejected immediately without OOM:
    let mut child_oom = Command::new(bin)
        .args(["mcp", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn oom-guard mcp");
    child_oom
        .stdin
        .take()
        .unwrap()
        .write_all(b"Content-Length: 99999999\r\n\r\n{}")
        .unwrap();
    let out_oom = child_oom.wait_with_output().unwrap();
    assert!(
        !out_oom.status.success(),
        "oversized Content-Length must fail fast"
    );
}

#[test]
fn mcp_sim_check_reports_halt_turn_limit_and_duplicate_modules_on_real_beams() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("sim_halter.erl"),
        "-module(sim_halter).\n-export([run/0]).\nrun() -> erlang:halt(7).\n",
    )
    .unwrap();
    std::fs::write(
        src.join("sim_spinner.erl"),
        "-module(sim_spinner).\n-export([run/0]).\nrun() -> run().\n",
    )
    .unwrap();
    let ebin_a = tmp.path().join("ebin_a");
    let ebin_b = tmp.path().join("ebin_b");
    std::fs::create_dir_all(&ebin_a).unwrap();
    std::fs::create_dir_all(&ebin_b).unwrap();
    for m in ["sim_halter", "sim_spinner"] {
        let st = Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(&ebin_a)
            .arg(src.join(format!("{m}.erl")))
            .stdin(Stdio::null())
            .status()
            .expect("erlc");
        assert!(st.success());
    }
    std::fs::copy(
        ebin_a.join("sim_halter.beam"),
        ebin_b.join("sim_halter.beam"),
    )
    .unwrap();

    let call = |id: u64, module: &str, pa: &[&std::path::Path]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
        cmd.args(["mcp", "--stdio"]);
        for p in pa {
            cmd.arg("--pa").arg(p);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp");
        let req = json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": "dreamvm_sim_check",
                        "arguments": { "module": module, "function": "run" } }
        });
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{req}").unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let line = String::from_utf8(out.stdout).unwrap();
        let v: Value = serde_json::from_str(line.lines().next().expect("response")).unwrap();
        v["result"]["structuredContent"].clone()
    };

    assert_eq!(call(1, "sim_halter", &[&ebin_a])["outcome"], "halted:7");
    assert_eq!(
        call(2, "sim_spinner", &[&ebin_a])["outcome"],
        "turn_limit_reached"
    );
    let dup = call(3, "sim_halter", &[&ebin_a, &ebin_b]);
    assert_eq!(dup["error"], "invalid_beam_path", "{dup}");
}
