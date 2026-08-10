//! Differential: `erts_debug:{get,set}_internal_state`, DREAM vs the pinned
//! OTP 29 -- specifically the three answers `ets_SUITE` reads.
//!
//! OTP gates this surface behind `available_internal_state`. While the gate is
//! shut every key raises `error:undef`; once it is open a key OTP does not
//! recognise raises `error:badarg`
//! (`erts/emulator/beam/erl_bif_info.c`, `erts_debug_get_internal_state_1` /
//! `erts_debug_set_internal_state_2`: the gate at the head, `BIF_ERROR(BIF_P,
//! BADARG)` at the tail). DREAM has no gate -- its internal state is
//! permanently available, which is what the `available_internal_state` key
//! itself reports -- so DREAM must give the answers OTP gives in the *enabled*
//! state.
//!
//! DREAM used to answer `undef` for every key but `available_internal_state`,
//! and that is not a smaller version of the same behaviour. It broke
//! `ets_SUITE` twice over:
//!
//! 1. **`ets_force_trap`.** `init_per_suite/1` and `end_per_suite/1` call it
//!    uncaught and branch on `ok` vs `notsup`. The knob is compiled in only
//!    under `ETS_DBG_FORCE_TRAP`, so a released C BEAM answers `notsup`; the
//!    `undef` failed the config function and Common Test auto-skipped all 163
//!    cases.
//! 2. **`wait` and `{process_status, Pid}`.** `wait_for_memory_deallocations/0`
//!    and `pid_status/1` both catch `error:undef`, enable the gate, and *call
//!    again* -- the correct response on a real C BEAM, where the second call
//!    then succeeds. On a VM that answers `undef` to a key it will never know,
//!    that is an infinite retry. It hung `ets_SUITE:default/1`, the first case
//!    to run once the auto-skip was lifted, with no output and no growth.
//!
//! Both ETS-suite verdicts here are honest non-support, not inert knobs:
//! `notsup` claims no force-trap build (DREAM has none, same as a released C
//! BEAM), and `badarg` on `wait` claims no thread-progress or deferred-
//! deallocation barrier (DREAM has none, and answering `ok` would promise a
//! barrier that does not exist).
//!
//! Each wedge-capable shape gets its own VM run, so a hang in one is never
//! reported as a verdict for another.

mod support;

use support::{otp_root, tempdir};

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The retry loops are infinite, so an unbounded run would trade a named
/// failure for a stuck CI job. Generous next to the <1s each probe needs on
/// either engine.
const WALL: Duration = Duration::from_secs(120);

/// The probe mirrors `ets_SUITE`'s own helpers rather than calling the BIFs in
/// isolation: what broke was the branch the suite takes and whether it
/// terminates, not the raw return values.
///
/// `available_internal_state` is set uncaught in `config_funs/0` exactly as
/// the suite sets it (`ets_SUITE.erl:250`). `wait_dealloc/1` and
/// `pid_status/1` reproduce their suite originals verbatim except that the
/// retry is counted, so a VM that loops answers `looped` instead of hanging
/// the test.
const PROBE_SRC: &str = r#"-module(dream_internal_state_probe).
-export([config_funs/0, wait_dealloc/0, pid_status/0]).

%% ets_SUITE:init_per_suite/1 and end_per_suite/1, reduced to their branches.
config_funs() ->
    Init =
        try
            erts_debug:set_internal_state(available_internal_state, true),
            case erts_debug:set_internal_state(ets_force_trap, true) of
                ok     -> suite_runs_with_force_trap;
                notsup -> suite_runs_without_force_trap;
                Other  -> {unexpected, Other}
            end
        catch
            C1:E1 -> {suite_skipped, C1, reason(E1)}
        end,
    End =
        try erts_debug:set_internal_state(ets_force_trap, false) of
            R -> {ok, R}
        catch
            C2:E2 -> {C2, reason(E2)}
        end,
    io:format("init_per_suite -> ~p~n", [Init]),
    io:format("end_per_suite  -> ~p~n", [End]),
    halt(0).

reason({R, _}) -> R;
reason(R)      -> R.

%% ets_SUITE:wait_for_memory_deallocations/0, with the retry counted.
wait_dealloc() ->
    io:format("wait_dealloc -> ~p~n", [wait_dealloc(0)]),
    halt(0).

wait_dealloc(N) when N > 3 -> looped;
wait_dealloc(N) ->
    try
        erts_debug:set_internal_state(wait, thread_progress),
        erts_debug:set_internal_state(wait, deallocations),
        waited
    catch
        error:undef ->
            erts_debug:set_internal_state(available_internal_state, true),
            wait_dealloc(N + 1);
        error:badarg ->
            slept
    end.

%% ets_SUITE:pid_status/1, with the retry counted.
pid_status() ->
    io:format("pid_status -> ~p~n", [pid_status(0)]),
    halt(0).

pid_status(N) when N > 3 -> looped;
pid_status(N) ->
    try erts_debug:get_internal_state({process_status, self()}) of
        S -> {status, S}
    catch
        error:undef ->
            erts_debug:set_internal_state(available_internal_state, true),
            pid_status(N + 1);
        error:badarg ->
            unavailable
    end.
"#;

struct Run {
    text: String,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect probe");
    Run {
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        timed_out,
        elapsed: started.elapsed(),
    }
}

/// Keep only the probe's verdict lines. C BEAM logs a warning report when
/// internal state is enabled; that banner is not part of the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

struct Probe {
    otp_root: PathBuf,
    dir: support::TempDir,
}

impl Probe {
    fn compile(label: &str) -> Option<Self> {
        let otp_root = otp_root()?;
        let dir = tempdir(label);
        let path = dir.join("dream_internal_state_probe.erl");
        std::fs::write(&path, PROBE_SRC).expect("write probe source");
        let status = Command::new(otp_root.join("bin").join("erlc"))
            .arg("-o")
            .arg(&*dir)
            .arg(&path)
            .status()
            .expect("run erlc");
        assert!(status.success(), "the pinned erlc must compile the probe");
        Some(Self { otp_root, dir })
    }

    fn run(&self, binary: PathBuf, dream: bool, entry: &str) -> Run {
        let mut command = Command::new(binary);
        if dream {
            command.arg("erl");
        }
        command
            .args(["-noshell", "-pa"])
            .arg(&*self.dir)
            .args(["-eval", &format!("dream_internal_state_probe:{entry}().")])
            .env("DREAM_OTP_ROOT", &self.otp_root)
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off");
        run_bounded(command)
    }

    fn oracle(&self, entry: &str) -> Run {
        let run = self.run(self.otp_root.join("bin").join("erl"), false, entry);
        assert!(
            !run.timed_out,
            "the OTP oracle must not hang on {entry} (took {:?}):\n{}",
            run.elapsed, run.text
        );
        run
    }

    fn dream(&self, entry: &str) -> Run {
        let run = self.run(support::dream_bin(), true, entry);
        assert!(
            !run.timed_out,
            "DREAM hung on {entry} -- the `undef` retry loop is back (ran {:?} \
             before the {WALL:?} bound). Output so far:\n{}",
            run.elapsed, run.text
        );
        run
    }
}

/// `ets_SUITE`'s config functions must reach the same branch on both engines.
/// This one really is an equality: `notsup` is the answer a released C BEAM
/// gives, and DREAM has exactly as much force-trap support as it does.
#[test]
fn dream_config_function_branches_match_otp() {
    let Some(probe) = Probe::compile("erts-debug-config-funs") else {
        return;
    };
    let oracle = probe.oracle("config_funs");
    let oracle_verdicts = verdicts(&oracle.text);

    // State the oracle's claim explicitly. An OTP built WITH
    // `ETS_DBG_FORCE_TRAP` would answer `ok`, and the comparison below would
    // still pass while testing a different contract.
    assert!(
        oracle_verdicts.contains("init_per_suite -> suite_runs_without_force_trap"),
        "the pinned OTP must be a non-force-trap build; it said:\n{oracle_verdicts}"
    );

    let dream = probe.dream("config_funs");
    assert_eq!(
        verdicts(&dream.text),
        oracle_verdicts,
        "DREAM must take the same branch a released C BEAM takes; an `undef` \
         here auto-skips all of ets_SUITE\n=== DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.text,
        oracle.text
    );
}

/// The `set_internal_state` retry loop. Not an equality with the oracle: OTP
/// really waits for thread progress, DREAM has no such barrier and says so.
/// What both must do is terminate, on a branch the caller understands.
#[test]
fn dream_wait_key_answers_badarg_rather_than_looping() {
    let Some(probe) = Probe::compile("erts-debug-wait") else {
        return;
    };
    let oracle = probe.oracle("wait_dealloc");
    assert!(
        verdicts(&oracle.text).contains("wait_dealloc -> waited"),
        "the pinned OTP must support the `wait` internal state; it said:\n{}",
        oracle.text
    );

    let dream = probe.dream("wait_dealloc");
    assert!(
        verdicts(&dream.text).contains("wait_dealloc -> slept"),
        "an unsupported `wait` must be badarg -- the suite's documented \
         \"this emulator does not have the wait internal state\" path -- not \
         an `undef` the caller retries forever;\n=== DREAM ===\n{}\n\
         === ORACLE ===\n{}",
        dream.text,
        oracle.text
    );
}

/// The `get_internal_state` half of the same gate, exercised through
/// `ets_SUITE:pid_status/1`'s retry.
#[test]
fn dream_unknown_get_internal_state_key_answers_badarg_rather_than_looping() {
    let Some(probe) = Probe::compile("erts-debug-pid-status") else {
        return;
    };
    let oracle = probe.oracle("pid_status");
    assert!(
        verdicts(&oracle.text).contains("pid_status -> {status,"),
        "the pinned OTP must support `{{process_status, Pid}}`; it said:\n{}",
        oracle.text
    );

    let dream = probe.dream("pid_status");
    assert!(
        verdicts(&dream.text).contains("pid_status -> unavailable"),
        "an unknown get_internal_state key must be badarg, not an `undef` the \
         caller retries forever;\n=== DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.text,
        oracle.text
    );
}
