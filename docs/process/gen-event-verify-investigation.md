# gen_event verification investigation

<!-- STATUS: RESOLVED -->
<!-- All 9 gen_event scenarios (start, add_handler, which_handlers, notify,
     sync_notify, call, swap_handler, delete_handler, stop) passed at the
     time of writing. The probe is on the regular gate (not #[ignore]). No
     open blockers were identified. Verified current as of 2026-06-06. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

All nine gen_event lifecycle scenarios pass. The probe `gen_event_probe.rs`
is on the regular gate. No DREAM bugs were found at the gen_event layer;
the one issue encountered was a probe design mistake (OTP `swap_handler`
init-args convention), documented below. This investigation is complete
and requires no follow-on work.

---

**Date**: 2026-06-06  
**Branch**: worktree-agent-a556d6bd237cd5a9a  
**OTP reference**: OTP 29.0.1 (`~/github/erlang/otp/lib/stdlib/src/gen_event.erl`)

## Motivation

`gen_event` is the OTP event-manager behaviour. It underlies
`error_logger`, `logger_server` (which drives `logger:*`), and many
third-party handler chains. Before expanding OTP parity coverage,
we need a ground-truth reading on which gen_event scenarios DREAM
executes cleanly and where the first blocker is.

## Probe design

Source: `crates/dreamvm-test-fixtures/sources/gen_event_probe.erl`  
Compiled to: `crates/dreamvm-test-fixtures/fixtures/gen_event_probe.beam`  
OTP fixture added: `crates/dreamvm-test-fixtures/fixtures/otp/gen_event.beam`  
Rust harness: `crates/dreamvm/tests/gen_event_probe.rs`

The probe (`gen_event_probe:run/0`) exercises the full lifecycle in
sequence:

```erlang
{ok, Mgr} = gen_event:start(),
ok         = gen_event:add_handler(Mgr, gen_event_probe, []),
[gen_event_probe] = gen_event:which_handlers(Mgr),
ok         = gen_event:notify(Mgr, test_event),
ok         = gen_event:sync_notify(Mgr, {sync, self()}),
%% handler sends {gen_event_probe_confirmed, N} -- tested with receive
Count      = gen_event:call(Mgr, gen_event_probe, get_count),
ok         = gen_event:swap_handler(Mgr, {gen_event_probe, swap_args},
                                        {gen_event_probe, {swap_init, Count}}),
ok         = gen_event:delete_handler(Mgr, gen_event_probe, del_args),
[]         = gen_event:which_handlers(Mgr),
ok         = gen_event:stop(Mgr).
```

The Rust harness runs the probe via `BootExecutor` with the full OTP 29.0.1
code path on the file system, then asserts `Ok(())`.

## OTP `swap_handler` init convention (clarification)

During probe development, the initial `init/1` clause for the swap
case was:

```erlang
init({swap_init, PrevCount}) -> {ok, PrevCount}.  %% WRONG
```

OTP gen_event calls the new handler as `NewMod:init({Args2, Term})`
where `Args2` is the second element of the `NewHandler` tuple passed to
`swap_handler/3` and `Term` is the return value of
`OldMod:terminate(Args1, State)`.

With `swap_handler(Mgr, {Mod, swap_args}, {Mod, {swap_init, Count}})`:
- `terminate(swap_args, State)` returns `swapped_ok`
- `init({{swap_init, Count}, swapped_ok})` is called

The corrected clause:

```erlang
init({{swap_init, PrevCount}, _PrevTerm}) -> {ok, PrevCount}.  %% correct
```

OTP source: `gen_event.erl` `server_swap_handler/6` (around line 1800,
calls `do_add_handler` with `{Args2, Term}` as InitArgs).

This is OTP behaviour, not a DREAM bug.

## Results

| Scenario       | API                          | OTP contract              | DREAM result |
|----------------|------------------------------|---------------------------|--------------|
| start          | `gen_event:start/0`          | `{ok, Pid}`               | PASS         |
| add_handler    | `gen_event:add_handler/3`    | `ok`                      | PASS         |
| which_handlers | `gen_event:which_handlers/1` | `[Module]`                | PASS         |
| notify         | `gen_event:notify/2`         | `ok` (async)              | PASS         |
| sync_notify    | `gen_event:sync_notify/2`    | `ok` (sync + receive)     | PASS         |
| call           | `gen_event:call/3`           | handler reply             | PASS         |
| swap_handler   | `gen_event:swap_handler/3`   | `ok`                      | PASS         |
| delete_handler | `gen_event:delete_handler/3` | `ok`                      | PASS         |
| stop           | `gen_event:stop/1`           | `ok`                      | PASS         |

**All 9 scenarios pass.**

## logger:* cross-check

`phase4_user_handler_fires` (in `crates/dreamvm/tests/`) exercises
`logger:log/2` end-to-end through the OTP `logger_server` gen_event
manager after `application:ensure_all_started(kernel)`. That test also
passes on this branch.

Since `logger_server` itself is a `gen_event` manager, the clean
gen_event result is consistent: the underlying event-manager machinery
is functional.

## Blockers

**None.** No DREAM bug was found at the gen_event layer.

The one issue encountered was a probe design bug (swap init-args
convention, described above). That is corrected in the committed
source.

## Artefacts committed

- `crates/dreamvm-test-fixtures/sources/gen_event_probe.erl` -- probe source
- `crates/dreamvm-test-fixtures/fixtures/gen_event_probe.beam` -- compiled fixture
- `crates/dreamvm-test-fixtures/fixtures/otp/gen_event.beam` -- OTP 29.0.1 copy
- `crates/dreamvm-test-fixtures/src/lib.rs` -- registry entries for both
- `crates/dreamvm/tests/gen_event_probe.rs` -- Rust harness (on regular gate)

## Follow-on implications

- gen_event is not a blocker for any current v0.6 work item.
- `error_logger` (a gen_event manager) and `logger_server` should be
  functional at the gen_event protocol level.
- The next logger-related investigation should focus on the
  `logger_olp` overload-protection layer and the handler-config
  persistence path (`logger_config` ETS tables), not the gen_event
  core.
