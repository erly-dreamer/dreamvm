//! A Rust process's sleep or timed receive waits at least its full timeout,
//! however far into a millisecond it starts, as OTP rounds a timeout up to the
//! next clock tick (`get_timeout_pos` in `erl_hl_timer.c`).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ProcessSpec, Vm, VmConfig};

const ROUNDS: u32 = 200;

/// Busy-waits `micros`, to spread the arms across the millisecond.
fn spin(micros: u32) {
    let until = Instant::now() + Duration::from_micros(u64::from(micros));
    while Instant::now() < until {}
}

#[test]
fn async_sleeps_and_timed_receives_never_end_early() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let mut early = Vec::new();
            for round in 0..ROUNDS {
                let wanted = Duration::from_millis(u64::from(1 + round % 4));
                spin(round * 37 % 1000);
                let started = Instant::now();
                if round % 2 == 0 {
                    ctx.sleep(wanted).await;
                } else {
                    let _ = ctx.recv_timeout::<i64>(wanted).await;
                }
                let took = started.elapsed();
                if took < wanted {
                    early.push((round, wanted, took));
                }
            }
            let _ = tx.send(early);
            Ok(())
        }))
        .expect("process starts");
    let early = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("process reports");
    assert!(early.is_empty(), "timeouts ended early: {early:?}");
    let _ = vm.stop_blocking();
}
