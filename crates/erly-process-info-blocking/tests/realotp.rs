//! Real-OTP integration tests for `erly-process-info`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-process-info --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - Connect, call `list_processes()`, assert non-empty.
//! - Pick a pid, call `info(pid)`, assert status / priority / message_queue_len
//!   are populated.
//! - Call `info_items(pid, &[Memory, Reductions])`, assert both fields are
//!   populated.
//! - Construct a dead pid, call `info(dead)`, assert `Ok(None)`.
//! - On OTP 27.2+, `Item::Label` is supported; query it and assert no
//!   `UnexpectedReply` (an unlabeled process returns `{label, undefined}`
//!   which decodes to `label: Some(None)`).

use std::time::Duration;

use erly_etf::Term;
use erly_otp_harness::{
    OtpFixture, OtpNodeSpec, SentinelStep, expected_otp_major, selected_otp_version,
};
use erly_process_info::{ProcessPriority, ProcessStatus};
use erly_process_info_blocking::{Item, MonitorTarget, ProcessInfoClient, ProcessInfoClientError};
use erly_symbols::{Atom, Pid};

fn connect_to_fixture(fixture: &OtpFixture) -> ProcessInfoClient {
    fixture
        .connect_live_with_retry(
            "pitest_client",
            std::time::Duration::from_secs(10),
            |local, peer, cookie, opts| ProcessInfoClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.list_processes() {
                Ok(_) => SentinelStep::Ready,
                Err(ProcessInfoClientError::NodeDown { .. })
                | Err(ProcessInfoClientError::RpcTimeout { .. })
                | Err(ProcessInfoClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("list_processes sentinel: {e:?}")),
            },
        )
        .expect("warmed ProcessInfoClient within 10s")
}

fn selected_otp_version_pair() -> (u32, u32) {
    if let Some(version) = selected_otp_version() {
        let mut parts = version.split('.');
        let major = parts
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .unwrap_or(0);
        let minor = parts
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .unwrap_or(0);
        (major, minor)
    } else {
        (expected_otp_major(), 0)
    }
}

fn process_label_available() -> bool {
    let (major, minor) = selected_otp_version_pair();
    major > 27 || (major == 27 && minor >= 2)
}

/// Connect, exercise list_processes, info, info_items, and dead-pid handling.
#[test]
fn process_info_live_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processinfotest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- list_processes --
    let pids = live.list_processes().expect("list_processes");
    assert!(
        !pids.is_empty(),
        "list_processes should return at least the init/kernel_sup processes"
    );
    eprintln!("list_processes: {} pids", pids.len());

    // -- info (default 17-item set) --
    let pid = pids[0].clone();
    let info = live
        .info(pid.clone())
        .expect("info call")
        .expect("process should be alive");

    // Variant-level assertions against real OTP. Spot-checking that
    // status / priority are Some(_) caught populated-vs-empty but not
    // variant-misrouting (the SysStatus.module bug shape -- decoder
    // claims one variant, OTP produces another). Asserting on the
    // variant set itself locks the decoder against real OTP's atom set.
    let status = info
        .status
        .as_ref()
        .expect("status should be populated by the default info call");
    assert!(
        matches!(
            status,
            ProcessStatus::Exiting
                | ProcessStatus::GarbageCollecting
                | ProcessStatus::Waiting
                | ProcessStatus::Running
                | ProcessStatus::Runnable
                | ProcessStatus::Suspended
        ),
        "status must be a documented ProcessStatus variant; got {status:?}"
    );
    let priority = info
        .priority
        .as_ref()
        .expect("priority should be populated by the default info call");
    assert!(
        matches!(
            priority,
            ProcessPriority::Low
                | ProcessPriority::Normal
                | ProcessPriority::High
                | ProcessPriority::Max
        ),
        "priority must be a documented ProcessPriority variant; got {priority:?}"
    );
    assert!(
        info.message_queue_len.is_some(),
        "message_queue_len should be populated by the default info call"
    );
    eprintln!(
        "info: status={status:?}, priority={priority:?}, message_queue_len={:?}",
        info.message_queue_len
    );

    // info_items: memory + reductions, plus label where OTP supports it.
    let mut items = vec![Item::Memory, Item::Reductions];
    if process_label_available() {
        items.push(Item::Label);
    }
    let info2 = live
        .info_items(pid, &items)
        .expect("info_items call")
        .expect("process should still be alive");

    assert!(
        info2.memory.is_some(),
        "memory should be populated when explicitly requested"
    );
    assert!(
        info2.reductions.is_some(),
        "reductions should be populated when explicitly requested"
    );
    if process_label_available() {
        assert!(
            info2.label.is_some(),
            "label should be populated when explicitly requested"
        );
    }
    eprintln!(
        "info_items: memory={:?}, reductions={:?}, label={:?}",
        info2.memory, info2.reductions, info2.label
    );

    // -- dead pid -> Ok(None) --
    let node_atom = Atom::from_utf8(fixture.node_name().as_bytes()).expect("valid atom");
    let dead_pid = Pid::new(node_atom, 999_999, 0, 1);
    let dead_result = live
        .info(dead_pid)
        .expect("info on dead pid should not error");
    assert!(
        dead_result.is_none(),
        "info on dead pid should return Ok(None), got {dead_result:?}"
    );
    eprintln!("dead pid test: Ok(None) as expected");

    live.close();
}

/// `process_info(Pid, [{dictionary, Key}])` decodes as `{{dictionary, Key}, Value}`.
///
/// `erl_bif_info.c:852` sets `ERTS_PI_FLAG_KEY_TUPLE2` for the DictionaryKey
/// item; `process_info_aux` at `:2334` wraps the entry as `{{dictionary, Key}, Value}`.
/// `erlang.erl:8403`: `{{dictionary, Key :: term()}, Value :: term()}`.
///
/// The per-key dictionary query is the primary surface for DictionaryKey; the
/// self-symmetric decoder test that previously used the wrong atom-key wire shape
/// would have passed even with a broken decoder.
#[test]
fn dictionary_key_query_against_real_otp() {
    // Spawn a process that puts {:k, :v} in its dictionary, registers itself as
    // `erly_dictkey_holder`, then blocks. The registered name is the readiness
    // signal.
    let eval = "spawn(fun() -> \
                    erlang:put(dict_k, dict_v), \
                    register(erly_dictkey_holder, self()), \
                    receive _ -> ok end \
                end), \
                timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processinfodictkeytest").eval(eval)) {
        Some(f) => f,
        None => return,
    };
    assert!(
        fixture.wait_for_registered_name("erly_dictkey_holder", Duration::from_secs(10)),
        "holder process did not register within 10s"
    );

    let mut live = connect_to_fixture(&fixture);

    // Resolve the registered name to a Pid via list_processes + info scan.
    // Simpler: use the fact that whereis is not on this client; iterate
    // all processes and find the one with registered_name = erly_dictkey_holder.
    let pids = live.list_processes().expect("list_processes");
    let holder_pid = pids
        .iter()
        .find(|pid| {
            if let Ok(Some(info)) = live.info((*pid).clone()) {
                info.registered_name
                    .as_ref()
                    .is_some_and(|a| a.as_str() == "erly_dictkey_holder")
            } else {
                false
            }
        })
        .cloned()
        .expect("erly_dictkey_holder process not found");

    let key = Term::Atom(Atom::from_utf8(b"dict_k").expect("valid atom"));
    let result = live
        .info_items(holder_pid, &[Item::DictionaryKey(key.clone())])
        .expect("info_items call")
        .expect("process should be alive");

    assert_eq!(
        result.dictionary_keys.len(),
        1,
        "expected one dictionary_keys entry, got {:?}",
        result.dictionary_keys
    );
    let entry = &result.dictionary_keys[0];
    assert_eq!(entry.key, key, "key should match the requested key");
    let value = entry.value.as_ref().expect("dict_k should be present");
    let value_atom = match value {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom value, got {other:?}"),
    };
    assert_eq!(
        value_atom, "dict_v",
        "dict_k value should be dict_v, got {value_atom:?}"
    );
    eprintln!("dictionary_key realotp: key={key:?} value={value:?}");

    live.close();
}

/// `process_info(Pid, monitors)` decodes `{time_offset, clock_service}` entries.
///
/// `erl_bif_info.c:1830-1847`: `ERTS_MON_TYPE_TIME_OFFSET` emits
/// `{time_offset, clock_service}`. The OTP type spec at `erlang.erl:8420-8422`
/// lists only `process | port` -- that spec is incomplete relative to the
/// implementation (see `docs/process/upstream-issues.md`).
#[test]
fn time_offset_monitor_against_real_otp() {
    // Spawn a process that calls `erlang:monitor(time_offset, clock_service)`,
    // registers itself, then blocks. The registered name is the readiness signal.
    let eval = "spawn(fun() -> \
                    erlang:monitor(time_offset, clock_service), \
                    register(erly_timeoffset_holder, self()), \
                    receive _ -> ok end \
                end), \
                timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processinfomonitortest").eval(eval)) {
        Some(f) => f,
        None => return,
    };
    assert!(
        fixture.wait_for_registered_name("erly_timeoffset_holder", Duration::from_secs(10)),
        "holder process did not register within 10s"
    );

    let mut live = connect_to_fixture(&fixture);

    let pids = live.list_processes().expect("list_processes");
    let holder_pid = pids
        .iter()
        .find(|pid| {
            if let Ok(Some(info)) = live.info((*pid).clone()) {
                info.registered_name
                    .as_ref()
                    .is_some_and(|a| a.as_str() == "erly_timeoffset_holder")
            } else {
                false
            }
        })
        .cloned()
        .expect("erly_timeoffset_holder process not found");

    let result = live
        .info_items(holder_pid, &[Item::Monitors])
        .expect("info_items call")
        .expect("process should be alive");

    let monitors = result.monitors.expect("monitors should be populated");
    let has_time_offset = monitors
        .iter()
        .any(|m| matches!(m, MonitorTarget::TimeOffset(_)));
    assert!(
        has_time_offset,
        "expected a TimeOffset monitor entry, got: {monitors:?}"
    );
    eprintln!("time_offset monitor realotp: monitors={monitors:?}");

    live.close();
}

/// `process_flag_save_calls` against a real peer-local pid: default 0,
/// set to 5, then restore to 0 -- each call returns the *previous* value.
///
/// `erlang.erl::process_flag/3` (lines 5507-5522) requires `Pid` to be
/// local to the executing node; over RPC that is the peer node, so the
/// target here is a pid drawn from the peer's own `list_processes()`
/// (the fixture's `code_server`, guaranteed to be alive for the fixture's
/// lifetime and never touched by `save_calls` elsewhere in this suite).
#[test]
fn process_flag_save_calls_live_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processflagtest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    let pids = live.list_processes().expect("list_processes");
    let target = pids
        .iter()
        .find(|pid| {
            matches!(
                live.info((*pid).clone()),
                Ok(Some(ref info))
                    if info
                        .registered_name
                        .as_ref()
                        .is_some_and(|a| a.as_str() == "code_server")
            )
        })
        .cloned()
        .expect("code_server process not found");

    let old1 = live
        .process_flag_save_calls(target.clone(), 5)
        .expect("process_flag_save_calls(5)");
    assert_eq!(old1, 0, "save_calls default should be 0 before this test");

    let old2 = live
        .process_flag_save_calls(target, 0)
        .expect("process_flag_save_calls(0)");
    assert_eq!(old2, 5, "previous value should reflect the just-set 5");

    live.close();
}

/// A non-local pid raises `badarg`, surfacing as `ProcessInfoClientError::BadRpc`.
///
/// Constructs a pid whose node atom differs from the peer's node name --
/// `erlang.erl` line 5514: "Failure: badarg if Pid is not a local process".
#[test]
fn process_flag_save_calls_nonlocal_pid_is_badrpc() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("processflagnonlocaltest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let foreign_node = Atom::from_utf8(b"nonexistent_node@127.0.0.1").expect("valid atom");
    let nonlocal_pid = Pid::new(foreign_node, 1, 0, 1);

    let err = live
        .process_flag_save_calls(nonlocal_pid, 1)
        .expect_err("non-local pid should raise badarg -> BadRpc");
    assert!(
        matches!(err, ProcessInfoClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );

    live.close();
}
