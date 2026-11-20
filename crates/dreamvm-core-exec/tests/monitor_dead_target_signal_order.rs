//! Differential: a monitor on an already-dead process answers with `noproc`
//! *after* every signal that process sent the monitoring process before it
//! exited.
//!
//! The pinned OTP's reference manual ("Signals", `ref_man_processes.md`) gives
//! the only ordering guarantee: signals from one entity to another arrive in
//! send order. A `monitor` signal that finds no process is answered by a
//! `down` signal from that process identifier (ERTS `monitor/2` in
//! `erts/emulator/beam/bif.c` queues it with
//! `erts_proc_sig_send_monitor_down(NULL, Id, ...)`), so it cannot overtake a
//! message the process sent while it was alive. `file_io_server:do_start/4`
//! relies on this: its child sends `{Ref, {error, Reason}}` and exits before
//! the parent's `monitor/2`, and the parent must take the error message rather
//! than `{'DOWN', _, _, _, noproc}`.
//!
//! The race only exists with parallel schedulers, so the probe repeats it on a
//! four-thread pool and counts both the rounds that met a dead target and the
//! rounds whose `DOWN` overtook the earlier message.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_word::{AtomTable, RawWord};

const ROUNDS: i64 = 400;

const PROBE_SRC: &str = r#"-module(monitor_dead_order).
-export([run/1]).

%% Returns Overtaken * 10000 + NoprocRounds.
run(Rounds) -> run(Rounds, 0, 0).

run(0, Overtaken, Noproc) ->
    Overtaken * 10000 + Noproc;
run(N, Overtaken, Noproc) ->
    Self = self(),
    Child = spawn(fun() -> Self ! {sent_before_exit, self()} end),
    wait_dead(Child),
    Ref = monitor(process, Child),
    First = receive M1 -> M1 end,
    Second = receive M2 -> M2 end,
    case {First, Second} of
        {{sent_before_exit, Child}, {'DOWN', Ref, process, Child, noproc}} ->
            run(N - 1, Overtaken, Noproc + 1);
        {{sent_before_exit, Child}, {'DOWN', Ref, process, Child, _}} ->
            run(N - 1, Overtaken, Noproc);
        {{'DOWN', Ref, process, Child, _}, {sent_before_exit, Child}} ->
            run(N - 1, Overtaken + 1, Noproc)
    end.

wait_dead(Pid) ->
    case is_process_alive(Pid) of
        true -> wait_dead(Pid);
        false -> ok
    end.
"#;

#[test]
fn monitor_of_dead_process_orders_noproc_after_its_earlier_messages_like_otp() {
    let scratch =
        std::env::temp_dir().join(format!("dreamvm_monitor_dead_order_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let src = scratch.join("monitor_dead_order.erl");
    std::fs::write(&src, PROBE_SRC).unwrap();

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");
    let status = Command::new(erlc)
        .args(["-o", scratch.to_str().unwrap(), src.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile monitor_dead_order.erl");

    let eval = format!("io:format(\"ORACLE: ~w~n\", [monitor_dead_order:run({ROUNDS})]), halt(0).");
    let otp_out = Command::new(erl)
        .args(["-noshell", "-pa", scratch.to_str().unwrap(), "-eval", &eval])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(otp_out.status.success(), "OTP oracle failed: {otp_out:?}");
    let oracle: i64 = String::from_utf8(otp_out.stdout)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("ORACLE: "))
        .expect("missing ORACLE: line")
        .trim()
        .parse()
        .unwrap();
    assert_eq!(oracle / 10000, 0, "OTP never lets DOWN overtake: {oracle}");
    assert!(oracle % 10000 > 0, "OTP oracle must meet dead targets");

    let beam = std::fs::read(scratch.join("monitor_dead_order.beam")).unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&beam, &atoms).unwrap());
    let cs = Arc::new(cs);

    let mut pool = MultiSchedulerPool::new(4, cs, atoms, 32);
    let probe = pool.spawn_beam_mfa(
        "monitor_dead_order",
        "run",
        &[DetachedTerm::immediate(RawWord::small(ROUNDS))],
    );
    assert!(
        pool.wait_until_idle(Duration::from_secs(20)),
        "pool must finish {ROUNDS} monitor rounds"
    );
    let record = pool.completed_record(probe).expect("probe must complete");
    let result = match record.normal_return {
        Some(DetachedTerm::Immediate(w)) => w.as_small().unwrap(),
        other => panic!(
            "probe failed: normal={other:?}, exit_reason={:?}",
            record.exit_reason
        ),
    };
    pool.clear_completed_records();
    pool.shutdown_and_join();
    let _ = std::fs::remove_dir_all(&scratch);

    let (overtaken, noproc) = (result / 10000, result % 10000);
    assert!(noproc > 0, "no round monitored an already-dead process");
    assert_eq!(
        overtaken, 0,
        "{overtaken} of {ROUNDS} noproc DOWNs overtook a message the dead \
         process sent first ({noproc} rounds met a dead target)"
    );
}
