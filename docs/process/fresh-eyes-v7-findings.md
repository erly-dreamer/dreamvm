# Fresh-eyes v7 review -- findings

Date: 2026-06-07. Worktree: `agent-slot-3` (`.claude/agent-pool/slot-3`),
base SHA `4cec1483` (fresh-eyes-v6-findings.md).

Scope: 10 commits:
- sched Phase 5 decomposition (SchedulerIo, helpers.rs, run_loop split)
- GC live-extent narrowing forward-port into run_loop split
- prim_tty Phase 1b async read_nif trap-future via tokio AsyncFd
- prim_tty F1/F2/F3 fixes (POLLHUP, OPOST off, TCSANOW)
- Phase 2 boot lift (interactive-shell flag, `dream erl` subcommand)
- erts_debug audit + BIF surface expansion

Read-only review -- no source files modified. One commit at end for this
document. Severity ladder: **critical** (correctness bug on real OTP fixtures or
production-equivalent path), **important** (latent OTP-divergence or perf/wedge
hazard reachable from production code), **nit** (smell, documentation gap,
low-impact divergence).

---

## Target 1 -- prim_tty F1 fix: `tty_is_open/2` fd-argument type mismatch

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs`.

### F1 (important) -- `tty_is_open/2` matches on integer fd but OTP always passes an atom

The v6 fix (`4939902a`) wired the POLLHUP poll correctly and gated on a
numeric `fd_select`:

```rust
let fd_select = match &fd.0 {
    Repr::Int(0) => 0,
    Repr::Int(_) => 1,
    _ => return Err(badarg()),  // <-- this branch fires on every real call
};
```

OTP's `tty_is_open(TTY, Fd)` second argument is an atom (`stdin`, `stdout`,
or `stderr`), not an integer. The NIF resolves it via `tty_get_fd` which maps
`atom_stdin -> fileno(stdin)` etc. (`prim_tty_nif.c:228-239`). The Erlang
calling convention does not pass raw integers here.

Consequence: any call from `prim_tty.erl` with a real atom Fd will hit the
`_ => return Err(badarg())` arm and raise `error:badarg`. The POLLHUP logic
is wired correctly but is unreachable because the argument type gate is wrong.

Fix sketch: match on `Repr::Atom(a)` and map `"stdin"` -> `fd_in()`, else
`fd_out()`. Drop the `Repr::Int` arms (no caller uses integers here).

OTP authority: `erts/emulator/nifs/common/prim_tty_nif.c:228-239`
(`tty_get_fd`: atom_stdin / atom_stdout / atom_stderr -> fileno).

---

## Target 2 -- prim_tty Phase 1b: `read_nif` async trap

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs`.

### F2 (nit) -- EINTR returns `{ok, <<>>}` but OTP document says "zero-byte read re-arms"

OTP's comment in the source and DREAM's Phase 1b doc say EINTR returns
`{ok, <<>>}` (bounce through Erlang). DREAM implements this correctly in
`read_nif_via_async_fd`: EINTR returns `{ok, <<>>}`, EAGAIN loops via
`clear_ready()`. The behaviours are fine.

However, the module-level doc comment at line 23 says `{ok, <<>>}` on
`EAGAIN/EINTR`, and the inline comment at line 736 says "Same as OTP: treat
EINTR as a zero-byte read." But the implementation does NOT treat them
identically: EAGAIN loops (re-arms + re-awaits), while EINTR returns
immediately. This diverges from the stated "same as OTP" claim but is
arguably more correct: a spurious EAGAIN should not bounce the Erlang loop;
EINTR should. The divergence from the doc comment is the issue, not the
behaviour itself.

Fix sketch: update the doc comment at line 23 and the inline INTR comment to
clarify the distinction: EAGAIN re-arms (avoids round-trip); EINTR returns
`{ok, <<>>}` (matching OTP).

### F3 (nit) -- `read_nif` test `read_nif_round_trips_through_pty` uses `#[ignore]` with a known workaround documented

The test is `#[ignore]`d because of a known single-thread runtime race
(`current_thread runtime can hang when the AsyncFd readable wakeup races with
the master-side write`). The comment points to
`docs/design/interactive-erl-shell.md Phase 1b open question`.

This is acknowledged debt. The fact that the test is ignored rather than
deleted is correct. No action needed -- just noting it as a test gap for
regression coverage.

---

## Target 3 -- sched Phase 5 + GC forward-port

Files: `crates/dreamvm-sched/src/run_loop/mod.rs`,
`crates/dreamvm-sched/src/run_loop/helpers.rs`,
`crates/dreamvm-sched/src/run_loop/drain.rs`.

### F4 (important) -- `long_schedule` message: `out` MFA is `in` MFA (same value for both)

In `run_one` at the long_schedule emission site (around line 439-444 of
`run_loop/mod.rs`), `build_long_schedule_msg` is called as:

```rust
let msg = build_long_schedule_msg(
    &pid_term,
    elapsed_ms,
    &in_mfa_term,
    &in_mfa_term,   // <-- should be out_mfa_term, but there is no distinct out_mfa
    &self.env.atom_table,
);
```

Both `in` and `out` positions receive the same `in_mfa_term`. In OTP,
`{in, InMfa}` is the function the process was running when it was scheduled
in, and `{out, OutMfa}` is the function at context-out time. DREAM computes
`in_mfa_term` after the slot (from the current IP, which is the post-slot
IP), so it is neither a faithful `in` (the pre-slot entry MFA) nor a faithful
`out` (which OTP leaves as `undefined` in most cases). The comment on line
409 says `{out, undefined}` should be emitted but the code passes
`in_mfa_term` for `out`.

Consequence: system_monitor watchers using the `{in, ...}` / `{out, ...}`
fields of `long_schedule` messages will see the same MFA for both, rather
than `{out, undefined}` (OTP's typical behaviour). Tooling that diffs `in`
vs `out` to detect stuck functions will not work correctly.

OTP authority: `erl_trace.c:1499-1521`
(`monitor_long_schedule_proc_session`: `in_fp`, `out_fp` passed separately;
`out_fp` is undefined if not sampled at context-out).

Fix sketch: pass `atom_undefined_from_table(&self.env.atom_table)` as the
`out_mfa` argument; the `in_mfa_term` should be sampled before the slot
(at IP prior to dispatch) rather than after. Alternatively, make the
approximation explicit in the message: always pass `undefined` for `out` to
match OTP's typical production behaviour.

### F5 (important) -- `gc_minor_start` event emitted AFTER the GC, not before

In `run_one` at lines 796-819 of `run_loop/mod.rs`, the GC trace chain emits
`gc_minor_start` followed by `gc_minor_end` -- but both are emitted AFTER
`gc_minor` has already run. The `heap_before_gc` value (sampled before the
collect) is used correctly for the `gc_minor_start` heap word count, but the
event itself arrives at the tracer process AFTER the fact.

OTP semantics: `trace_gc(p, am_gc_minor_start, ...)` is called BEFORE the
GC sweep, and `am_gc_minor_end` after (`erl_gc.c` / `erl_trace.c:1439`).
A tracer process reading both events sees a causal sequence: `gc_minor_start`
signals "GC about to run; heap is N words" and `gc_minor_end` signals "GC
completed; heap is M words". DREAM's sequence collapses both into a single
post-hoc pair.

Consequence: tools that use the `gc_minor_start` event to measure GC pause
duration (timestamp from `gc_minor_start` to `gc_minor_end`) will measure ~0
delay (events arrive back-to-back), never capturing the real pause. Rare in
practice since DREAM single-schedules without preemption, but the trace
contract is wrong.

Fix sketch: emit `gc_minor_start` (with `heap_before_gc`) before calling
`proc.heap.gc_minor(...)`, then emit `gc_minor_end` after. This requires
either moving the trace emission into the `proc` borrow block (where the emit
conflict was noted), or extracting the tracer into a separate step before the
collect. The borrow-checker concern is real (emit needs `table.send` which
conflicts with `&mut Process`), but it can be resolved by copying the
`tracer_pid` and `heap_before` before the `proc` borrow block.

OTP authority: `erts/emulator/beam/erl_gc.c::garbage_collect_0` (direct GC
call path) and `erl_trace.c:1439`.

### F6 (nit) -- `deliver_monitor_msg` comment says "responsible for waking" but never does

`helpers.rs::deliver_monitor_msg` (lines 313-328) documents that "the outer
caller is responsible for waking the monitor process if needed" -- and that
is indeed what the two callers do. The function comment is accurate. However,
the function is named `deliver_monitor_msg` but uses `table.send` (which does
NOT flip status), while the callers each repeat the wake pattern. This is a
usability hazard: a future caller might forget the wake step.

No real bug here; the pattern is documented. Raising as a nit: consider
renaming the function to `queue_monitor_msg_no_wake` or making it also wake
the process (eliminating the repeated pattern in callers) for clarity.

### F7 (nit) -- sched decomposition is coherent; no structural concerns

The Phase 5 split (SchedulerIo, helpers.rs, drain.rs, module_load.rs,
mod.rs) is clean. Module visibility is correct (`pub(super)` for helpers
used across run_loop submodules, `pub(crate)` where needed). The
`gc_x_root_extent` function staying in `lib.rs` with direct unit tests is
correct (it is also used by tests in `lib.rs`). The GC live-extent forward-
port (`8f6f0cb3`) correctly applies `take_gc_live_hint()` and slices
`x_regs[..x_root_extent]`.

---

## Target 4 -- Phase 2 boot lift: interactive-shell flag

Files: `crates/dreamvm-interp/src/lib.rs`,
`crates/dreamvm-cli/src/daemon_cmd.rs`,
`crates/dreamvm-cli/src/main.rs`.

### F8 (nit) -- `init_get_arguments_answer` with explicit `-user` in interactive mode omits the entry correctly but test name is misleading

Test `init_get_arguments_omits_user_entry_when_explicit_user_in_interactive_shell_mode`
(line 15175 of lib.rs) asserts that when `interactive_shell = true` AND an
explicit `-user` flag is passed, the synthesised `dreamvm_user_io` entry is
absent. This is correct behaviour (the filter at line 2785 uses
`!explicit_user && !interactive_shell`, so explicit user + shell = entry
omitted). But the test name says "omits" which is accurate.

The question is whether this is the right behaviour: an explicit `-user peer`
in interactive-shell mode should presumably still be honoured via the
`get_argument` path (which it is -- `init_get_argument_answer` returns the
explicit value at line 2283), but `init_get_arguments/0` omits the `user`
entry entirely. A caller walking `get_arguments()` for the user key would not
see the explicit `-user` value.

This is a latent inconsistency: `get_argument(user)` and `get_arguments()`
disagree when `interactive_shell = true` and an explicit `-user` flag is
present. OTP's `user_sup` uses `get_argument(user)` (not `get_arguments()`),
so this is not a production blocker, but it's a spec violation.

OTP authority: `init.erl` -- `get_argument(K)` and `get_arguments()` must
return consistent information for the same key.

### F9 (nit) -- `dream erl` forces `shell = true` correctly but does not propagate erl_flags like the argv[0]=erl path

In `main.rs` at line 232-240, `Command::Erl(mut args)` forces `args.shell =
true` then calls `daemon_cmd::run(args)`. The argv[0]=erl path
(`run_as_erl`) passes erl_flags as trailing args. The `dream erl` path uses
`DaemonArgs` directly (CLAP-parsed). This is a design choice (documented in
the commit message). Noting it as a nit: `dream erl --help` should describe
that erl_flags can be passed as trailing args, which currently works through
CLAP's `trailing_var_arg` on `DaemonArgs`. No action needed if the design is
intentional.

---

## Target 5 -- erts_debug audit

File: `crates/dreamvm-bif-erlang/src/erts_debug.rs`.

### F10 (important) -- `map_info/1` raises `badarg` for non-map; OTP raises `badmap`

`bif_erts_debug_map_info_1` at line 339:

```rust
_ => {
    // Non-map: BEAM raises badmap. We approximate with badarg since
    // DREAM does not have a dedicated badmap exception constructor
    // accessible here without an interner.
    Err(Exception::badarg_no_interner())
}
```

The comment acknowledges this. OTP's `erts_debug_map_info_1` (`erl_map.c:3301-3309`)
explicitly calls `BIF_ERROR(BIF_P, BADMAP)` for non-map inputs (`p->fvalue = ARG`
for the additional context term). `BADMAP` and `BADARG` are distinct exception
reasons in OTP; tools and test suites that catch `{error, {badmap, Term}}`
will miss DREAM's `badarg` and vice versa.

This is noted in the code comment as a known approximation due to the missing
interner. The backlog should track providing `badmap` support accessible from
no-interner contexts (the same issue exists in other BIFs that raise
non-standard errors without interner access).

OTP authority: `erts/emulator/beam/erl_map.c:3301-3309`.

### F11 (nit) -- `erts_debug:same/2` semantics documented correctly, implementation acceptable

The comment on `bif_erts_debug_same_2` (lines 156-164) correctly explains
why structural equality is the right approximation for a system without heap
sharing. The primary consumer (`erts_debug:size/1`) uses `same/2` as a
sharing-detection guard; using structural equality is strictly more
conservative (never false-negatives on real sharing). No action needed.

### F12 (nit) -- `get_internal_state/1` always returns `true` for `available_internal_state`

OTP's `get_internal_state(available_internal_state)` returns `false` until
`set_internal_state(available_internal_state, true)` has been called in the
same session. DREAM always returns `true` regardless.

Consequence: any test that checks whether internal state is available before
enabling it (e.g. a first call expects `false`) will see `true` from DREAM.
The `set_internal_state_2` implementation returns `false` (the "was false"
value), which is consistent with the "first call, state was previously false"
contract -- but `get_internal_state` always returns `true` even on the very
first call, before any set call. This is mildly inconsistent.

Low impact in practice: OTP test suites that call `get_internal_state` before
`set_internal_state` are unusual. Noting as a nit.

---

## Target 6 -- inets investigation probe

File: `crates/dreamvm/tests/inets_probe.rs`.

### F13 (nit) -- probe is well-structured; `#[ignore]` contract is honest

The probe is `#[ignore]`d with a clear reason ("step 4 (httpc round-trip) is
slow in debug mode"). The setup pattern (mise OTP root detection, BootScript
structure, Tokio multi-thread runtime with `enable_all`) matches the
established probe pattern. Steps 1-4b pass; step 5 is honestly blocked and
documented in the investigation doc.

The 100M slot budget (`with_apply_slot_budget(100_000_000)`) is a large
multiplier. No structural concerns.

---

## Summary

| Severity | Count | Findings |
|----------|-------|---------|
| Critical | 0 | -- |
| Important | 4 | F1, F4, F5, F10 |
| Nit | 9 | F2, F3, F6, F7, F8, F9, F11, F12, F13 |

**Key highlights:**

- **F1** (important): `tty_is_open/2` second-argument type gate matches
  `Repr::Int` but OTP always passes an atom (`stdin`/`stdout`/`stderr`). The
  POLLHUP logic is correct but unreachable -- every real call raises `badarg`.
  Fix: match on `Repr::Atom`.

- **F4** (important): `long_schedule` monitor message passes `in_mfa_term`
  for both the `{in, ...}` and `{out, ...}` fields. OTP uses `undefined` for
  `out` in the typical case. Tooling that reads both fields gets duplicated
  data.

- **F5** (important): GC trace events `gc_minor_start` and `gc_minor_end`
  are both emitted AFTER the GC runs. OTP emits `gc_minor_start` before and
  `gc_minor_end` after. Pause-time measurement from traces will show ~0 delay.

- **F10** (important): `erts_debug:map_info/1` raises `badarg` for non-map
  inputs; OTP raises `badmap`. The code acknowledges the approximation but it
  is a BEAM-compat divergence.
