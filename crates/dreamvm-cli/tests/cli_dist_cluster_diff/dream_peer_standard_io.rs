//! `peer:start` over standard I/O against a re-executed binary.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;

/// PEER-1: the `peer:start(#{connection => standard_io})` round-trip.
///
/// OTP's `peer` module boots a child node by re-executing this binary with an
/// argv that carries `-user peer` (and no clap subcommand token). The argv-
/// routing half of this round-trip is fixed: `is_peer_self_spawn` routes that
/// argv to the OTP-flag node-boot path instead of letting it die on a clap
/// usage error (proved by the `unit_tests::peer_self_spawn_*` unit tests in
/// `main.rs`). The child now BOOTS as a node.
///
/// This test asserts the FULL end-to-end contract: the child writes
/// `{started, node()}` back over the stdio control channel and answers
/// `peer:call(Pid, erlang, node, [])`. Closing the `-user <Mod>` user-process
/// gap made it pass: DREAM now honours OTP's `-user <Mod>` boot flag
/// (`user_sup:check_flags/3` -> `{list_to_atom(User), start, []}` ->
/// `apply(peer, start, [])`, `lib/kernel/src/user_sup.erl:124,105`) by starting
/// `<Mod>:start/0` as the `user` process. `peer:start/0`'s `io_server/0` opens
/// the `{fd, 0, 1}` control port, registers `user`, and writes the
/// `{started, node()}` handshake back to the origin -- so `peer:start/1` returns
/// `{ok, Pid, Node}` and `peer:call(Pid, erlang, node, [])` answers `Node`,
/// matching OTP 29.0.5 (`node =:= call`). The bounded `wait_boot` keeps a wedge
/// from hanging the suite.
/// RAII reaper for a `peer:start(#{connection => standard_io})` child node.
///
/// A standard_io peer child re-executes the binary as
/// `dreamvm -sname <name> -user peer`. In OTP the child self-halts when the
/// origin dies (origin death -> child stdin EOF on its `{fd, 0, 1}` control
/// port -> `erlang:halt(1)`). DREAM's child only halts on a *clean* origin
/// shutdown (the origin's `peer:stop` -> `port_close` explicitly kills the
/// child OS process); it does NOT yet self-halt when the origin dies
/// *uncleanly* -- e.g. when assert_cmd's `.timeout()` SIGKILLs the parent
/// `erl` because the round-trip wedged, so the in-eval `peer:stop` never runs.
/// Without a safety net that wedge would orphan a child daemon (holding a node
/// name, an epmd registration, and ports), degrading the whole test
/// environment. This guard SIGKILLs any surviving `-sname <name> -user peer`
/// process on drop -- pass, fail, or panic -- so the test never leaks a child.
/// The systematic gap (child self-halt on uncleanly-killed origin) is tracked
/// in `docs/process/backlog.md`; mirrors the `EpmdGuard` reap-on-drop pattern.
#[cfg(unix)]
struct PeerChildReaper {
    name: String,
}

#[cfg(unix)]
impl PeerChildReaper {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

#[cfg(unix)]
impl Drop for PeerChildReaper {
    fn drop(&mut self) {
        // Scope the kill to our unique node name so a concurrent peer test's
        // child is never touched. The pattern matches the *child* argv
        // (`-sname <name> -user peer`); it deliberately omits the leading
        // hyphen so `pkill` does not parse the pattern as a flag, and the
        // `sname ` prefix means it cannot match the parent `erl`'s own argv
        // (which carries `name => '<name>'`, not `-sname <name>`).
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", &format!("sname {} -user peer", self.name)])
            .status();
    }
}

#[test]
fn peer_start_standard_io_round_trip_matches_otp() {
    // A deterministic, process-unique peer node name lets the reaper scope its
    // SIGKILL to exactly this test's child (vs `peer:random_name()`, whose name
    // Rust would not know up front).
    let peer_name = format!("dream_peer_rt_{}", std::process::id());
    // Belt-and-suspenders: reap the child on test exit even if the round-trip
    // wedges and the timeout SIGKILLs the parent before `peer:stop` runs.
    #[cfg(unix)]
    let _reaper = PeerChildReaper::new(&peer_name);

    // `match=true` is printed only when the round-trip's `{ok, Pid, Node}` and
    // `peer:call(Pid, erlang, node, [])` agree -- the OTP-matching contract.
    let eval = format!(
        "R = (catch peer:start(#{{connection => standard_io, \
         name => '{peer_name}', wait_boot => 15000}})), \
         case R of {{ok, Pid, Node}} -> \
         Call = peer:call(Pid, erlang, node, []), \
         io:format(\"PEER_OK node=~p match=~p~n\", [Node, Call =:= Node]), \
         peer:stop(Pid); \
         Other -> io:format(\"PEER_FAIL ~p~n\", [Other]) end, halt()."
    );
    dreamvm_cli()
        .args(["erl", "-noshell", "-eval", &eval])
        // 1.0s isolated, but the round-trip boots a whole peer child node
        // (wait_boot => 15000 alone) then handshakes + calls it. A saturated
        // full-workspace sweep tripped the old 60s cap at 60.07s -- the child
        // boot/handshake stretched past it under contention. 120s keeps the
        // watchdog well clear of the 15s internal boot budget under load while
        // still bounding a genuinely-wedged round-trip (env-fragile cap class).
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .success()
        .stdout(predicate::str::contains("PEER_OK"))
        .stdout(predicate::str::contains("match=true"));
}

/// The re-exec gate must recognise BOTH of OTP's flag sigils, not just `-`.
///
/// `peer:command_line/2` is `PreArgs ++ NameArg ++ CmdOpts ++ StartCmd`, and
/// `name_arg(error, error, _) -> []` (`lib/stdlib/src/peer.erl`), so an unnamed
/// peer puts the CALLER's `args` first in the child argv. Emulator flags carry
/// `+`: `erlexec.c`'s `switch (argv[i][0])` has a `case '+'` beside its
/// `case '-'`, rewriting `+X` to `-X` for the emulator's own `Eargs`.
///
/// So this call re-execs the launcher as `["+S1:1", "-user", "peer"]`. Keying
/// the gate on `-` alone dropped that into clap, which answered `unrecognized
/// subcommand '+S1:1'` and exited 2; `peer` reported
/// `{'EXIT', {boot_failed, {exit_status, 2}}}`, and on the connection modes
/// that cannot observe a child's status it reported nothing at all until the
/// boot timeout -- the exact silent failure the gate exists to prevent.
///
/// `+S1:1` is load-bearing as the probe: it asks the child for one scheduler,
/// so the reply proves the flag reached the emulator rather than being
/// swallowed. OTP answers `PEER_OK 1`.
/// Reap the unnamed `+S1:1` peer child on any exit, including a panic or a
/// regression that wedges the round-trip. `+S1:1 -user peer` is an argv no
/// other test in the workspace produces.
#[cfg(unix)]
struct PlusFlagPeerChildReaper;

#[cfg(unix)]
impl Drop for PlusFlagPeerChildReaper {
    fn drop(&mut self) {
        // The pattern omits the leading `+` for the same reason
        // `PeerChildReaper` omits the leading `-`: `pkill` must not read the
        // pattern as a flag.
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", "S1:1 -user peer"])
            .status();
    }
}

#[test]
fn peer_start_with_a_leading_emulator_flag_matches_otp() {
    // The child must be UNNAMED: `NameArg` precedes `CmdOpts`, so naming it
    // would put `-sname <name>` first and the `+` flag mid-argv, where the gate
    // never looks. That leaves nothing for `PeerChildReaper` to key on, so the
    // reaper here matches the argv this test alone produces.
    #[cfg(unix)]
    let _reaper = PlusFlagPeerChildReaper;

    let eval = "R = (catch peer:start(#{connection => standard_io, \
         args => [\"+S1:1\"], wait_boot => 20000})), \
         case R of {ok, Pid, _} -> \
         io:format(\"PEER_OK schedulers=~p~n\", \
                   [peer:call(Pid, erlang, system_info, [schedulers])]), \
         peer:stop(Pid); \
         Other -> io:format(\"PEER_FAIL ~p~n\", [Other]) end, halt().";

    dreamvm_cli()
        .args(["erl", "-noshell", "-eval", eval])
        // Same env-fragile cap class as the round-trip test above: this boots a
        // whole child node (20s internal boot budget) and calls it.
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .success()
        .stdout(predicate::str::contains("PEER_OK"))
        .stdout(predicate::str::contains("schedulers=1"));
}

/// PEER-2: a `peer:start(#{connection => standard_io})` child must self-halt
/// when its origin dies *uncleanly* (no `peer:stop`).
///
/// OTP contract (`stdlib/src/peer.erl`): the child opens its `{fd, 0, 1}`
/// control port `[eof, binary]`, so when the origin dies its stdin pipe
/// write-end closes; the child reads EOF, its `peer:io_server/0` receives
/// `{Port, eof}` and calls `erlang:halt(1)`. A *clean* `peer:stop` instead has
/// the origin `port_close` the child (killing the OS process from the origin
/// side), so the leak only surfaces when the origin is killed without running
/// its in-eval `peer:stop` -- e.g. a crashed or SIGKILLed origin.
///
/// We act as the origin: boot the child over a pipe, let it reach
/// `io_server_loop`, then close the pipe's write-end WITHOUT a clean stop and
/// assert the child exits with code 1. Before the fix the child reparented to
/// PID 1 and survived forever: the EOF *did* drive `erlang:halt(1)` ->
/// `RunResult::HaltRequested`, but `run_until_signal`'s shutdown unconditionally
/// awaited the in-flight off-tick dist-accept task, which on an idle node is
/// parked on an inbound connection that never arrives -- blocking the process
/// exit indefinitely. The fix aborts that accept task on the forced-exit path.
#[cfg(unix)]
#[test]
fn peer_standard_io_child_self_halts_on_unclean_origin_death() {
    use std::process::{Command, Stdio};

    let peer_name = format!("dream_peer_eof_{}", std::process::id());
    // Reap the child on any exit (incl. panic / a regression that re-introduces
    // the hang) so a failing run never leaks a `-sname _ -user peer` daemon.
    let _reaper = PeerChildReaper::new(&peer_name);

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(bin)
        .args(["-sname", &peer_name, "-user", "peer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn standard_io peer child");

    // Let the child boot far enough to open its `{fd, 0, 1}` control port and
    // enter `io_server_loop`. Until we close the pipe it idles awaiting origin
    // traffic, so it must still be running here.
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "child must still be running before the origin 'dies' (boot failure?)"
    );

    // Origin death: drop the pipe's write-end. The child's stdin (fd 0)
    // read-end now has no writer -> EOF -> `{Port, eof}` -> `erlang:halt(1)`.
    drop(child.stdin.take());

    // Poll for self-halt. The halt latency is bounded by the idle-select
    // backstop, so allow a generous window (the bug it guards against is the
    // child surviving *forever*, not a few seconds of latency).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "peer child did not self-halt within 30s of origin death (stdin EOF); \
                 it survived its origin -- the standard_io reap contract is broken"
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    // OTP's `io_server` calls `erlang:halt(1)` on `{Port, eof}`.
    assert_eq!(
        status.code(),
        Some(1),
        "peer child must halt with code 1 (erlang:halt(1)) on origin-death EOF"
    );
}
