//! Integration tests for `dreamvm debug` (DAP JSON-RPC server & scoped freeze guardrails).

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn encode_dap(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).expect("json");
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

fn decode_all_dap(mut raw: &[u8]) -> Vec<Value> {
    let mut frames = Vec::new();
    while let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        let hdr = std::str::from_utf8(&raw[..hdr_end]).expect("utf8 header");
        let len = hdr
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length:"))
            .and_then(|s| s.trim().parse::<usize>().ok())
            .expect("Content-Length");
        let start = hdr_end + 4;
        let val: Value = serde_json::from_slice(&raw[start..start + len]).expect("json body");
        frames.push(val);
        raw = &raw[start + len..];
    }
    frames
}

#[test]
fn dream_debug_dap_stdio_hits_cow_breakpoint_and_surfaces_shadow_stack() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_src = tmp.path().join("dap_target.erl");
    std::fs::write(
        &erl_src,
        r#"-module(dap_target).
-export([entry/1, stop_here/1]).

entry(N) ->
    tail_hop(N, 40).

tail_hop(0, Acc) ->
    ?MODULE:stop_here(Acc);
tail_hop(N, Acc) ->
    tail_hop(N - 1, Acc + 1).

stop_here(X) ->
    Y = erlang:abs(X) + 1,
    Y * 2.
"#,
    )
    .expect("write erl");

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(tmp.path())
        .arg(&erl_src)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed");

    let mut input = Vec::new();
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 1,
        "type": "request",
        "command": "initialize",
        "arguments": { "adapterID": "dreamvm" }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 2,
        "type": "request",
        "command": "launch",
        "arguments": {
            "beamPath": tmp.path().to_str().unwrap(),
            "module": "dap_target",
            "function": "entry",
            "args": [5]
        }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 3,
        "type": "request",
        "command": "setBreakpoints",
        "arguments": {
            "source": { "path": "dap_target.erl" },
            "breakpoints": [{ "line": 13 }]
        }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 4,
        "type": "request",
        "command": "configurationDone",
        "arguments": {}
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 5,
        "type": "request",
        "command": "stackTrace",
        "arguments": { "threadId": 1 }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 60,
        "type": "request",
        "command": "reverseContinue",
        "arguments": { "threadId": 1 }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 6,
        "type": "request",
        "command": "continue",
        "arguments": { "threadId": 1 }
    })));
    input.extend_from_slice(&encode_dap(&json!({
        "seq": 7,
        "type": "request",
        "command": "disconnect",
        "arguments": {}
    })));

    let bin = env!("CARGO_BIN_EXE_dreamvm");
    let mut child = Command::new(bin)
        .args(["debug", "dap", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm debug dap");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(&input)
        .expect("write dap requests");
    let out = child.wait_with_output().expect("wait dap");
    assert!(
        out.status.success(),
        "dap exited {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    let frames = decode_all_dap(&out.stdout);
    // Verify breakpoint verified on line 13:
    let set_bp = frames
        .iter()
        .find(|f| f.get("command").and_then(Value::as_str) == Some("setBreakpoints"))
        .expect("setBreakpoints response");
    assert_eq!(set_bp["body"]["breakpoints"][0]["verified"], true);

    // Verify `stopped` event emitted:
    assert!(
        frames.iter().any(|f| {
            f.get("type").and_then(Value::as_str) == Some("event")
                && f.get("event").and_then(Value::as_str) == Some("stopped")
        }),
        "expected stopped event in {frames:?}"
    );

    // Verify `stackTrace` includes both `stop_here` and `[elided] dap_target:tail_hop/1`:
    let st_resp = frames
        .iter()
        .find(|f| f.get("command").and_then(Value::as_str) == Some("stackTrace"))
        .expect("stackTrace response");
    let stack_str = serde_json::to_string(&st_resp["body"]["stackFrames"]).unwrap();
    assert!(
        stack_str.contains("dap_target:stop_here/1"),
        "missing leaf frame in {stack_str}"
    );
    assert!(
        stack_str.contains("[elided] dap_target:tail_hop/2"),
        "missing ShadowRing elided frame in {stack_str}"
    );

    // The elided frame carries the source location of the recorded call.
    let frames_json = &st_resp["body"]["stackFrames"];
    let elided = frames_json
        .as_array()
        .and_then(|f| {
            f.iter().find(|f| {
                f["name"]
                    .as_str()
                    .is_some_and(|n| n.contains("[elided] dap_target:tail_hop"))
            })
        })
        .expect("elided frame");
    assert!(
        elided["source"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("dap_target.erl")),
        "elided frame has no source: {elided}"
    );
    assert!(
        elided["line"].as_u64().unwrap_or(0) > 0,
        "elided frame has no line: {elided}"
    );

    // Rewinding to the launch state reports `entry`, not a breakpoint.
    let back = frames
        .iter()
        .position(|f| f["command"] == "reverseContinue")
        .expect("reverseContinue response");
    assert_eq!(frames[back]["success"], true, "{:?}", frames[back]);
    assert_eq!(frames[back + 1]["event"], "stopped");
    assert_eq!(frames[back + 1]["body"]["reason"], "entry");

    // Verify `dreamvm debug freeze <pid> --scope node` without `--dev-mode` refuses cleanly:
    let refused = Command::new(bin)
        .args(["debug", "freeze", "<0.1.0>", "--scope", "node", "--json"])
        .stdin(Stdio::null())
        .output()
        .expect("run freeze --scope node");
    assert!(!refused.status.success());
    let stderr_s = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr_s.contains("dev_mode_required") && stderr_s.contains("next_verbs"),
        "expected dev_mode_required + next_verbs in {stderr_s}"
    );
}
