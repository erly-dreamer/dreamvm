//! Differential: process enumeration answers about the NODE from every
//! scheduler, DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! `erlang:processes/0` walked the calling scheduler's resident process
//! records instead of the node-wide live set. On a multi-scheduler node that
//! is a silent wrong answer of the worst kind: the caller gets a plausible,
//! non-empty list that simply omits every process homed on a sibling, with no
//! error and no clue that anything was left out. Thirty known live pids, forty
//! reporters spread across `+S 12`:
//!
//! ```text
//! OTP 29.0.5    every scheduler 1-12:  30 of 30 known
//! DREAM         scheduler 1:           30 of 30 known
//!               schedulers 2-12:        0 of 30 known, 2 processes total
//! ```
//!
//! `is_process_alive/1` answered `true` for all thirty from every reporter,
//! because it already consulted the shared live set. So the two BIFs
//! contradicted each other about the same pid: one said the process exists,
//! the other declined to list it.
//!
//! ## Why a single-scheduler assertion would have proved nothing
//!
//! The split vanishes at `+S 1`, and it vanishes again whenever every reporter
//! happens to wake on scheduler 1 -- which is what a short `-noshell -eval`
//! probe does by default, since the boot process spawns its children onto its
//! own scheduler and nothing forces them off. That is precisely how this
//! survived: a probe that looks correct, a BIF that is wrong, and one
//! scheduler between them. This test therefore asserts on the WORST reporter,
//! and fails outright if the reporters did not actually spread -- an
//! accidentally-single-scheduler run must be a failure, not a pass.
//!
//! `+S 8` is forced on both engines so the host's core count does not decide
//! what the probe can see, and each reporter burns reductions before answering
//! so the load balancer has a reason to move it.
//!
//! ## What is asserted
//!
//! From every scheduler a reporter landed on:
//!
//!   - `erlang:processes/0` lists all thirty known pids.
//!   - `erlang:processes_iterator/0` + `processes_next/1` -- the streaming
//!     form of the same list -- yields all thirty. It reads the same batch
//!     BIF, so a scope regression in one is a scope regression in both.
//!   - `erlang:system_info(process_count)` is at least thirty-one. OTP's
//!     `erl_bif_info.c::system_info_1` answers it from `erts_ptab_count(
//!     &erts_proc)`, the same global table `bif.c::processes_0` walks with
//!     `erts_ptab_list`, so it cannot be smaller than the list it counts.
//!
//! Exact totals are deliberately not compared between engines: DREAM boots a
//! different set of system processes than OTP does, and the node is not
//! quiescent. The thirty pids the probe spawned itself are the invariant, and
//! they never exit while the reporters run.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Schedulers forced on both engines.
///
/// Above one, because the defect does not exist at one. Comfortably under the
/// smallest CI core count, because a scheduler with no core to run on cannot
/// receive a migrated reporter and the probe would then under-spread.
const SCHEDULERS: u32 = 8;

/// Known pids the probe spawns and then looks for.
const KNOWN: u64 = 30;

/// Distinct schedulers the reporters must be seen on for the run to count.
///
/// Two is enough to make the assertion meaningful -- the defect needs exactly
/// one reporter off the boot scheduler to show -- and low enough that a busy
/// host which parks half its schedulers does not turn a real pass into a
/// spurious failure.
const MIN_SCHEDULERS_OBSERVED: usize = 2;

/// Wall bound for the whole probe process, including VM boot.
const WALL: Duration = Duration::from_secs(120);

/// Spawn `KNOWN` parked processes, then have many reporters answer the three
/// enumeration questions from wherever the scheduler happens to run them.
///
/// The reporters burn reductions before reporting for one reason: a process
/// that answers immediately answers on its spawner's scheduler, and the whole
/// point is to be asked from somewhere else. `burn/1` is a plain countdown
/// rather than a sleep because a sleeping process is not work the balancer
/// will move.
const PROBE_SRC: &str = r#"-module(dream_enum_scope_probe).
-export([main/0]).

-define(KNOWN, 30).
-define(REPORTERS, 40).

main() ->
    Known = [spawn(fun () -> receive stop -> ok end end)
             || _ <- lists:seq(1, ?KNOWN)],
    Self = self(),
    _ = [spawn(fun () -> report(Self, Known) end) || _ <- lists:seq(1, ?REPORTERS)],
    Rows = collect(?REPORTERS, []),
    Scheds = lists:usort([S || {S, _, _, _, _} <- Rows]),
    io:format("schedulers -> ~p~n", [length(Scheds)]),
    io:format("min_list   -> ~p~n", [lists:min([L || {_, L, _, _, _} <- Rows])]),
    io:format("min_iter   -> ~p~n", [lists:min([I || {_, _, I, _, _} <- Rows])]),
    io:format("min_alive  -> ~p~n", [lists:min([A || {_, _, _, A, _} <- Rows])]),
    io:format("min_count  -> ~p~n", [lists:min([C || {_, _, _, _, C} <- Rows])]),
    io:format("per_sched  -> ~p~n", [worst_per_scheduler(Scheds, Rows)]),
    io:format("done~n"),
    halt(0).

%% `{Scheduler, WorstListSeen}` for each scheduler a reporter landed on, so a
%% failure report names which scheduler was blind rather than only saying that
%% one was.
worst_per_scheduler(Scheds, Rows) ->
    [{S, lists:min([L || {S0, L, _, _, _} <- Rows, S0 =:= S])} || S <- Scheds].

collect(0, Acc) -> Acc;
collect(N, Acc) ->
    receive Row -> collect(N - 1, [Row | Acc]) end.

report(Parent, Known) ->
    burn(300000),
    S = erlang:system_info(scheduler_id),
    All = processes(),
    Listed = length([P || P <- Known, lists:member(P, All)]),
    Iter = iter_all(erlang:processes_iterator(), []),
    Iterated = length([P || P <- Known, lists:member(P, Iter)]),
    Alive = length([P || P <- Known, is_process_alive(P)]),
    Count = erlang:system_info(process_count),
    Parent ! {S, Listed, Iterated, Alive, Count},
    ok.

iter_all(Iter, Acc) ->
    case erlang:processes_next(Iter) of
        none -> Acc;
        {Pid, Next} -> iter_all(Next, [Pid | Acc])
    end.

burn(0) -> ok;
burn(N) -> burn(N - 1).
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

/// The number the probe printed for one line prefix.
fn value(text: &str, prefix: &str) -> u64 {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(prefix))
        .and_then(|rest| rest.split("->").nth(1))
        .map(str::trim)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the probe must print a `{prefix}` line:\n{text}"))
}

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_enum_scope_probe:main()."])
        .env("ERL_FLAGS", format!("+S {SCHEDULERS}"))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_node_wide(label: &str, run: &Run, guidance: &str) {
    assert!(
        !run.timed_out,
        "{label} must finish the enumeration probe within {WALL:?} (took {:?}):\n{}",
        run.elapsed, run.text
    );

    // Guard the guard: an all-on-one-scheduler run reproduces the exact
    // conditions under which the defect is invisible, so it must not be
    // allowed to report success.
    let schedulers = value(&run.text, "schedulers") as usize;
    assert!(
        schedulers >= MIN_SCHEDULERS_OBSERVED,
        "{label} ran every reporter on {schedulers} scheduler(s), so this run cannot tell a \
         node-wide answer from a scheduler-local one. Raise the burn in the probe or check that \
         `+S {SCHEDULERS}` reached the VM; do NOT relax the assertions below to make it pass.\n{}",
        run.text
    );

    // `is_process_alive/1` is the control: if it cannot see the thirty either,
    // the probe lost the processes and nothing below is about enumeration.
    let alive = value(&run.text, "min_alive");
    assert_eq!(
        alive, KNOWN,
        "{label} must find all {KNOWN} known pids alive from every reporter; {alive} means the \
         probe's own processes died, not that enumeration is narrow.\n{}",
        run.text
    );

    let listed = value(&run.text, "min_list");
    assert_eq!(
        listed, KNOWN,
        "{label}: the worst reporter saw {listed} of {KNOWN} known pids in `erlang:processes/0` \
         while `is_process_alive/1` found all {KNOWN} from the same reporter.{guidance}\n{}",
        run.text
    );

    let iterated = value(&run.text, "min_iter");
    assert_eq!(
        iterated, KNOWN,
        "{label}: the worst reporter saw {iterated} of {KNOWN} known pids through \
         `processes_iterator/0` + `processes_next/1`.{guidance}\n{}",
        run.text
    );

    let count = value(&run.text, "min_count");
    assert!(
        count > KNOWN,
        "{label}: the worst reporter's `system_info(process_count)` was {count}, below the \
         {KNOWN} known pids plus the reporter itself. OTP answers it from `erts_ptab_count(\
         &erts_proc)`, the same global table `processes_0` walks, so it cannot be smaller than \
         the list.{guidance}\n{}",
        run.text
    );
}

#[test]
fn dream_process_enumeration_is_node_wide_from_every_scheduler() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("process-enumeration-scope");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_enum_scope_probe", PROBE_SRC);

    // The oracle establishes that the probe asks something a correct engine
    // answers, so a failure below is DREAM's rather than the probe's.
    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert_node_wide(
        "the OTP oracle",
        &oracle,
        " The probe is measuring itself, not the VM.",
    );

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_node_wide(
        "DREAM",
        &dream,
        " Process enumeration is a question about the NODE. DREAM gives each scheduler its own \
         resident process records and shares one `LiveSet` between them, so the enumeration BIFs \
         must read `ResidentOps::vm_live_pids` / `vm_live_count`; `resident_pids` / \
         `resident_count` answer only for the caller's own scheduler and silently drop every \
         process homed on a sibling.",
    );

    // Print both engines' rows on success too: the per-scheduler breakdown is
    // what shows a future reader that the run had the spread it needed, and it
    // is not visible from a green result otherwise.
    eprintln!(
        "OTP oracle:\n{}\nDREAM:\n{}",
        oracle.text.trim(),
        dream.text.trim()
    );
}
