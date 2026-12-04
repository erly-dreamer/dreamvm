use erly_etf::{Term, decode_with_prefix};
use erly_inspect::sys::{
    SysError, SysState, parse_change_code_reply, parse_get_log_reply, parse_get_state_reply,
    parse_get_status_reply, parse_no_debug_reply, parse_resume_reply, parse_suspend_reply,
    parse_terminate_reply, parse_trace_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/sys_oracle.toml");

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    setup_ops: String,
    bif: String,
    #[allow(dead_code)]
    call_args: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The frozen capture's scenario roster: one row per label. The reader
/// asserts every label is present exactly once so a truncated fixture (or
/// a repeated row) fails the oracle instead of silently shrinking
/// coverage to the remaining rows.
const EXPECTED_SCENARIOS: &[&str] = &[
    "get_status named local gen_server",
    "trace enables event printing",
    "trace timeout form disables event printing",
    "get_log extracts recorded events from debug structure",
    "get_status pid-targeted gen_server",
    "get_status suspended gen_server",
    "get_status explicit finite timeout",
    "get_state returns callback state atom",
    "get_state preserves badrpc-shaped callback state",
    "get_state explicit infinite timeout",
    "suspend returns ok",
    "resume returns ok after suspend",
    "no_debug returns ok after log_on",
    "terminate with normal reason returns ok",
    "change_code on suspended gen_server returns ok",
    "change_code explicit finite timeout returns ok",
];

/// Every dispatch label the reader understands; each must appear in the
/// fixture at least once.
const EXPECTED_DISPATCH_LABELS: &[&str] = &[
    "get_status",
    "get_status_pid",
    "get_status_timeout",
    "get_state",
    "get_state_timeout",
    "trace",
    "trace_timeout",
    "get_log",
    "suspend",
    "resume",
    "no_debug",
    "terminate",
    "change_code",
    "change_code_timeout",
];

/// Setup tokens the archived capture probe recognized; the probe failed the
/// capture loudly on anything else. The reader rejects other tokens so a
/// drifted row cannot silently change a derived expectation (e.g. the
/// Suspended projection in `assert_get_status`).
const KNOWN_SETUP_OPS: [&str; 4] = ["suspend", "log_on", "state_badrpc", "emit_event"];

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");

    // The capture must cover the complete frozen roster exactly once, and
    // every dispatch label must be exercised.
    let mut seen = std::collections::HashSet::new();
    for entry in &parsed.entry {
        let inserted = seen.insert(entry.description.as_str());
        assert!(
            inserted,
            "duplicate oracle scenario description: {:?}",
            entry.description
        );
        for op in entry.setup_ops.split(';').filter(|op| !op.is_empty()) {
            assert!(
                KNOWN_SETUP_OPS.contains(&op),
                "oracle setup op {op:?} is outside the capture probe's vocabulary"
            );
        }
    }
    for expected in EXPECTED_SCENARIOS {
        assert!(
            seen.contains(*expected),
            "oracle roster is missing scenario {expected:?}"
        );
    }
    for label in EXPECTED_DISPATCH_LABELS {
        assert!(
            parsed.entry.iter().any(|entry| &entry.bif == label),
            "oracle roster has no row for dispatch label {label:?}"
        );
    }
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn sys_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "get_status" | "get_status_pid" | "get_status_timeout" => {
                assert_get_status(entry, reply)
            }
            "get_state" | "get_state_timeout" => assert_get_state(entry, reply),
            "trace" | "trace_timeout" => {
                parse_trace_reply(reply, "sys:trace")
                    .unwrap_or_else(|error| panic!("{}: {error:?}", entry.description));
            }
            "get_log" => {
                let events = parse_get_log_reply(reply, "sys:get_log")
                    .unwrap_or_else(|error| panic!("{}: {error:?}", entry.description));
                assert!(
                    !events.is_empty(),
                    "{}: emitted event must be present",
                    entry.description
                );
            }
            "suspend" => assert_suspend(entry, reply),
            "resume" => assert_resume(entry, reply),
            "no_debug" => assert_no_debug(entry, reply),
            "terminate" => assert_terminate(entry, reply),
            "change_code" | "change_code_timeout" => assert_change_code(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-BIF assertion helpers
// ---------------------------------------------------------------------------

/// `sys:get_status/1` returns `{status, Pid, {module, gen_server}, [SItem]}`
/// (sys.erl `get_status/5` lines 1005-1016). The decoder produces
/// `SysStatus`; we assert module + sys_state + shape of the items list.
fn assert_get_status(entry: &Entry, reply: Term) {
    let status = parse_get_status_reply(reply, "sys:get_status").unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_status_reply failed: {e:?}",
            entry.description
        )
    });

    // The gen_server behaviour module is reported, NOT the user's callback.
    // Reference: sys.erl line 299 spec (`{module, Module :: module()}`);
    // see also `erly-inspect` crate docs ("Notes on design choices").
    assert_eq!(
        status.module.as_str(),
        "gen_server",
        "{}: SysStatus.module should be gen_server (the behaviour), got {}",
        entry.description,
        status.module.as_str()
    );

    // sys_state depends on declared setup_ops: `suspend` setup -> Suspended;
    // otherwise Running (sys.erl do_cmd clauses lines 931-934).
    let expected_state = if entry.setup_ops.split(';').any(|op| op == "suspend") {
        SysState::Suspended
    } else {
        SysState::Running
    };
    assert_eq!(
        status.sys_state, expected_state,
        "{}: SysStatus.sys_state should be {:?}, got {:?}",
        entry.description, expected_state, status.sys_state
    );

    // The pid and parent fields vary per test run; assert shape only.
    // The decoder already confirmed they're `Pid` variants via its
    // non-pid -> DecodeStatus arm (sys.erl lines 1005-1016 construct the
    // items list with `self()` and the parent argument). Reaching this
    // point means the structural decode succeeded against the real OTP
    // bytes; further assertions on opaque fields (pdict, debug, misc)
    // are out of scope at v0.1 -- see `erly-inspect` crate docs.
}

/// `sys:get_state/1` returns the bare State (sys.erl `get_state/1` lines
/// 341-345 unwraps `{ok, State} -> State`). The decoder is a lossless
/// passthrough, including when the callback state has the legacy RPC
/// failure shape `{badrpc, Reason}`.
fn assert_get_state(entry: &Entry, reply: Term) {
    let state = parse_get_state_reply(reply, "sys:get_state")
        .unwrap_or_else(|e| panic!("{}: parse_get_state_reply failed: {e:?}", entry.description));

    if entry
        .setup_ops
        .split(';')
        .any(|operation| operation == "state_badrpc")
    {
        assert!(
            matches!(
                &state,
                Term::Tuple(fields)
                    if fields
                        == &[
                            Term::Atom(erly_symbols::Atom::known("badrpc")),
                            Term::Atom(erly_symbols::Atom::known("legitimate_state")),
                        ]
            ),
            "{}: get_state must preserve the badrpc-shaped callback state, got {state:?}",
            entry.description
        );
    } else {
        assert!(
            matches!(&state, Term::Atom(atom) if atom.as_str() == "initial_state"),
            "{}: get_state should return atom initial_state, got {state:?}",
            entry.description
        );
    }
}

/// `sys:suspend/1` returns the bare atom `ok` (sys.erl `do_cmd(_, suspend, ...)`
/// line 931-932; `send_system_msg` line 750-751 unwraps the gen:call reply).
fn assert_suspend(entry: &Entry, reply: Term) {
    parse_suspend_reply(reply, "sys:suspend")
        .unwrap_or_else(|e| panic!("{}: parse_suspend_reply failed: {e:?}", entry.description));
}

/// `sys:resume/1` returns the bare atom `ok` (sys.erl `do_cmd(_, resume, ...)`
/// line 933-934).
fn assert_resume(entry: &Entry, reply: Term) {
    parse_resume_reply(reply, "sys:resume")
        .unwrap_or_else(|e| panic!("{}: parse_resume_reply failed: {e:?}", entry.description));
}

/// `sys:no_debug/1` returns the bare atom `ok` (sys.erl `no_debug/1` line 676
/// + `do_cmd(_, {debug, no_debug}, ...)` line 943-945 + `debug_cmd(no_debug,
/// ...)` line 1060-1061).
fn assert_no_debug(entry: &Entry, reply: Term) {
    parse_no_debug_reply(reply, "sys:no_debug")
        .unwrap_or_else(|e| panic!("{}: parse_no_debug_reply failed: {e:?}", entry.description));
}

/// `sys:terminate/2` returns the bare atom `ok` (sys.erl `do_cmd(_, {terminate,
/// Reason}, ...)` line 946-947). Termination is asynchronous; the reply
/// confirms delivery.
fn assert_terminate(entry: &Entry, reply: Term) {
    parse_terminate_reply(reply, "sys:terminate")
        .unwrap_or_else(|e| panic!("{}: parse_terminate_reply failed: {e:?}", entry.description));
}

/// `sys:change_code/4` returns `'ok' | {error, Reason}` (sys.erl spec lines
/// 517-524). For our `oracle_sys_cb:code_change/3` that returns
/// `{ok, upgraded_state}`, gen_server's `system_code_change/4` (gen_server.erl
/// lines 2667-2671) returns `{ok, _}`, and sys.erl's `do_change_code`
/// (lines 1073-1084) matches `{ok, _} = Res -> Res`, then `do_cmd`
/// (line 948-951) extracts `Res = ok` from the success 2-tuple. The
/// wire reply is the bare atom `ok`.
fn assert_change_code(entry: &Entry, reply: Term) {
    match parse_change_code_reply(reply, "sys:change_code") {
        Ok(()) => {}
        Err(SysError::ChangeCodeFailed { call, reason }) => {
            panic!(
                "{}: change_code unexpectedly failed (call={call}): {reason:?}",
                entry.description
            );
        }
        Err(e) => panic!(
            "{}: parse_change_code_reply failed: {e:?}",
            entry.description
        ),
    }
}
