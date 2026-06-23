//! Honest-reporting guard for the K-A chunk 6 scheduler-count flip.
//!
//! The non-distributed daemon's effective BEAM-scheduler count (`+S`) is
//! resolved by `resolve_scheduler_count` in `daemon_cmd.rs`. This suite asserts
//! that the resolution is HONEST end to end: `erlang:system_info(schedulers)`
//! reports the count the runtime is ACTUALLY running, at every rung of the
//! precedence ladder. There is no reporting hack -- `system_info(schedulers)`
//! reads the live `scheduler_info.scheduler_count` the pool booted with, so a
//! green assertion here means the spawned thread count and the reported count
//! agree.
//!
//! ## Precedence (highest wins), all clamped to `>= 1`
//!
//! 1. Explicit `+S N` on the command line.
//! 2. The `DREAM_SCHEDULERS` environment variable.
//! 3. The production default: `std::thread::available_parallelism()` (CPU
//!    cores), matching C BEAM.
//!
//! ## Why the test must opt out of the debug pin
//!
//! `resolve_scheduler_count` pins UNCONFIGURED **debug** builds (what
//! `cargo test` spawns) to a modest N=2 so a full `cargo test --workspace`
//! does not boot ~90 cores-thread VMs concurrently and get SIGKILLed. That pin
//! would mask the real cores default this guard exists to observe, so the
//! default-case test sets `DREAM_SCHEDULERS_NO_TEST_PIN=1` to disable ONLY the
//! pin (the explicit-`+S` and `DREAM_SCHEDULERS` rungs are unaffected by it).
//! Production (release) builds never apply the pin, so this measures exactly
//! what a real `dream` daemon does at its default.

use std::path::PathBuf;
use std::process::Command;

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(
        bin.exists(),
        "CARGO_BIN_EXE_dreamvm-cli does not exist: {}",
        bin.display()
    );
    bin
}

/// Run `dream erl [+S n] -noshell -eval 'print schedulers'` with the given
/// extra env and return the reported scheduler count. `extra_env` lets a case
/// set `DREAM_SCHEDULERS` and/or `DREAM_SCHEDULERS_NO_TEST_PIN`.
fn reported_schedulers(plus_s: Option<u32>, extra_env: &[(&str, &str)]) -> usize {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("erl");
    if let Some(n) = plus_s {
        cmd.arg("+S").arg(n.to_string());
    }
    cmd.arg("-noshell")
        .arg("-eval")
        .arg("io:format(\"SCHEDULERS=~p~n\", [erlang:system_info(schedulers)]), halt(0).");
    cmd.env("RUST_LOG", "off");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn dream erl -eval");
    assert!(
        out.status.success(),
        "dream erl -eval exited non-zero: {:?}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("SCHEDULERS="))
        .unwrap_or_else(|| panic!("no SCHEDULERS= line in stdout:\n{stdout}"));
    line.trim()
        .parse::<usize>()
        .unwrap_or_else(|_| panic!("SCHEDULERS value not an integer: {line:?}"))
}

/// The host's logical-core count -- the value `available_parallelism()` returns
/// inside the spawned VM. Same call, same host, so it is the exact expectation.
fn host_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

/// The production default (no `+S`, no `DREAM_SCHEDULERS`) is the logical-core
/// count, matching C BEAM -- and the VM HONESTLY runs that many schedulers
/// (`system_info(schedulers)` reads the live count). Opt out of the debug
/// test-pin so we observe the real default rather than the modest N=2 pin.
#[test]
fn default_is_available_parallelism_and_honestly_reported() {
    let cores = host_cores();
    let reported = reported_schedulers(None, &[("DREAM_SCHEDULERS_NO_TEST_PIN", "1")]);
    assert_eq!(
        reported, cores,
        "default scheduler count should equal available_parallelism() ({cores}) \
         and be honestly reported, got {reported}"
    );
}

/// `DREAM_SCHEDULERS` overrides the cores default (with the pin opted out so the
/// cores rung, not the pin, is what the env is outranking).
#[test]
fn dream_schedulers_env_overrides_cores_default() {
    let reported = reported_schedulers(
        None,
        &[
            ("DREAM_SCHEDULERS", "3"),
            ("DREAM_SCHEDULERS_NO_TEST_PIN", "1"),
        ],
    );
    assert_eq!(
        reported, 3,
        "DREAM_SCHEDULERS=3 should win over the cores default, got {reported}"
    );
}

/// An explicit `+S N` outranks BOTH `DREAM_SCHEDULERS` and the cores default.
#[test]
fn explicit_plus_s_outranks_env_and_cores() {
    // +S 4 with DREAM_SCHEDULERS=3 set: +S must win.
    let reported = reported_schedulers(
        Some(4),
        &[
            ("DREAM_SCHEDULERS", "3"),
            ("DREAM_SCHEDULERS_NO_TEST_PIN", "1"),
        ],
    );
    assert_eq!(
        reported, 4,
        "+S 4 should outrank DREAM_SCHEDULERS=3 and the cores default, got {reported}"
    );
}

/// The full precedence chain in one assertion: +S > DREAM_SCHEDULERS > cores.
/// Guards against a future refactor silently reordering the rungs.
#[test]
fn precedence_chain_plus_s_over_env_over_cores() {
    let cores = host_cores();
    // Rung 3: cores (pin opted out).
    assert_eq!(
        reported_schedulers(None, &[("DREAM_SCHEDULERS_NO_TEST_PIN", "1")]),
        cores,
        "rung 3 (cores default)"
    );
    // Rung 2: env beats cores.
    assert_eq!(
        reported_schedulers(
            None,
            &[
                ("DREAM_SCHEDULERS", "2"),
                ("DREAM_SCHEDULERS_NO_TEST_PIN", "1"),
            ],
        ),
        2,
        "rung 2 (DREAM_SCHEDULERS)"
    );
    // Rung 1: +S beats env and cores.
    assert_eq!(
        reported_schedulers(
            Some(5),
            &[
                ("DREAM_SCHEDULERS", "2"),
                ("DREAM_SCHEDULERS_NO_TEST_PIN", "1"),
            ],
        ),
        5,
        "rung 1 (+S)"
    );
}
