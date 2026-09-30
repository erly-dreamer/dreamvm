//! A `kill` exit signal delivered to a process parked in a `receive` (with or
//! without an `after` clause) must terminate it UNTRAPPABLY -- it must NOT
//! surface as a catchable `exit:killed` exception that an enclosing
//! `try ... catch` can swallow.
//!
//! This is the supervisor `exit(Child, kill)` escalation path: a child that
//! traps exit and ignores `shutdown` past its timeout is force-killed while its
//! gen_server is parked in a `receive ... after`. On C BEAM the kill is
//! unconditional -- `handle_exit_signal` rewrites `kill` -> `killed` and calls
//! `erts_set_self_exiting(c_p, killed)` directly, never routing through
//! `handle_error` / the catch stack (`erl_proc_sig_queue.c:4768-4782`).
//!
//! Pre-fix, DREAM drained the kill at the `LoopRec` / `Wait` / `WaitTimeout`
//! boundary and raised it as an ORDINARY exit-class exception, which the
//! dispatch loop then offered to the catch stack -- so a `try` around the
//! `receive` caught `exit:killed`, ran its handler, and the child survived its
//! kill and exited with the handler's reason instead of `killed`. A silent
//! BEAM-compat divergence: a force-killed child would refuse to die, hanging
//! supervisor shutdown.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `mise exec erlang -- escript`):
//!   probe_after_infinity/0 -> killed
//!   probe_after_timeout/0  -> killed
//!   probe_plain_receive/0  -> killed
//!
//! Each probe spawns a child blocked in the named receive shape wrapped in a
//! `try ... catch C:R -> error({caught,C,R}) end`, watches it with a trap_exit
//! watcher, then `exit(Child, kill)`s it. The watcher reports the child's exit
//! reason. The correct (untrappable) result is the atom `killed`. Pre-fix DREAM
//! returns `{{caught,exit,killed}, _Stack}` -- the catch swallowed the kill.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "kill_uncatchable_in_receive";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("kill_uncatchable_in_receive fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn killed() -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(b"killed").unwrap())
}

/// `kill` to a process parked in `receive after infinity` inside a `try` must
/// terminate it `killed` -- the `try` must NOT catch it.
#[test]
fn kill_is_uncatchable_in_receive_after_infinity() {
    assert_eq!(
        run("probe_after_infinity"),
        killed(),
        "a `kill` arriving at a `receive after infinity` inside a `try` must \
         terminate the process `killed`, not surface as a catchable \
         `exit:killed` the `try` swallows"
    );
}

/// `kill` to a process parked in `receive after T` (timer armed) inside a `try`
/// must terminate it `killed` -- the supervisor force-kill escalation shape.
#[test]
fn kill_is_uncatchable_in_receive_after_timeout() {
    assert_eq!(
        run("probe_after_timeout"),
        killed(),
        "a `kill` arriving at a `receive after T` inside a `try` must terminate \
         the process `killed` (the supervisor force-kill path), not be caught"
    );
}

/// `kill` to a process parked in a plain `receive` (no `after`) inside a `try`
/// must terminate it `killed`.
#[test]
fn kill_is_uncatchable_in_plain_receive() {
    assert_eq!(
        run("probe_plain_receive"),
        killed(),
        "a `kill` arriving at a plain `receive` inside a `try` must terminate \
         the process `killed`, not be caught"
    );
}
