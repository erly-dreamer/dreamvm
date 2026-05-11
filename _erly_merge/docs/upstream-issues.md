# Upstream issues

Findings worth filing against upstream projects (OTP, rebar3, etc.)
surfaced while building rizer. An entry stays here even after the
upstream issue is filed (with the link) so we keep an audit trail;
entries are pruned only when the underlying issue is fixed *and*
the fix has shipped in a release we support.

Each entry: title, project / module, found while, status, body.
Status is `noted` (not yet filed), `filed: <url>` (open upstream),
or `fixed: <release>` (merged + shipped).

---

## OTP `pg`: `which_groups` non-empty-groups invariant is local-only

- **Project / module:** `erlang/otp`, `lib/kernel/src/pg.erl`
- **Found while:** building `rizer-pg`.
- **Status:** noted
- **Body:**

  The canonical OTP reference for `pg:which_groups/0,1` says the
  function "returns a list of all known groups." The module-level
  documentation also documents "non-existing group is considered
  empty (containing no processes)" and that groups "are
  automatically created when any process joins, and are removed
  when all processes leave the group."

  The local-node update path enforces this invariant: when a
  local process leaves a group and the membership drops to
  empty, `pg.erl` lines 478-479 do `ets:delete(Scope, Group)`.

  The non-local update path (when a remote node's update arrives
  via the data-publisher exchange) does **not** perform the
  symmetric empty check. `pg.erl` lines 518-526 unconditionally
  `ets:insert(Scope, {Group, Add ++ (All -- Remove), Local})`
  for the existing-row case, and `{Group, Add, []}` for the
  new-row case. If a remote node removes its last member of a
  group it owned exclusively, the local ETS table can transiently
  carry `{Group, [], LocalPids}` (or `{Group, [], []}`) until the
  next local-side update clears it. `which_groups` then returns
  that group with empty membership.

  Either the documentation should caveat that the non-empty
  guarantee is local-update-only and that multi-node clusters
  may transiently expose empty rows, or the non-local branch
  should perform the same empty check the local branch does.

---

## OTP `'receive'` trace: timeout-path event indistinguishable from real `timeout` consumption

- **Project / module:** `erlang/otp`, ERTS trace machinery
  (`erts/emulator/beam/emu/msg_instrs.tab`,
  `erts/emulator/beam/jit/beam_jit_common.cpp`,
  `erts/emulator/beam/erl_trace.c`)
- **Found while:** investigating a false-negative report from the
  rizer-tools `rizer-trace-engine` Msg011 heuristic
  (send-to-receive-ratio detector).
- **Status:** noted (documentation gap candidate, not a bug)
- **Body:**

  When a process executes `receive ... after N -> ... end` and the
  timeout branch fires (no message consumed from the mailbox), ERTS
  emits a `{trace, Pid, 'receive', timeout}` event on the receive
  trace flag. The emission is the explicit
  `trace_receive(c_p, am_clock_service, am_timeout)` call at
  `msg_instrs.tab:276` (and the JIT analogue at
  `beam_jit_common.cpp:1244`).

  The trace event is **structurally identical** to a real
  consumption of the literal atom `timeout`: e.g. `Pid ! timeout`
  followed by `receive timeout -> ... end` in the receiving process
  produces the same `{trace, Pid, 'receive', timeout}` event tuple.
  Verified empirically on OTP 28.3 with two test programs (one
  exercising five timeout-path variants, one comparing the
  real-`timeout`-atom case against the after-N case): the events
  are byte-for-byte identical except for the timestamp.

  The `from` argument (`am_clock_service` for the timeout path; the
  sending pid for a real send) is *not* surfaced in the standard
  event tuple per `erl_trace.c::trace_receive` lines 850-868 (which
  documents the emitted shapes as `{trace, Pid, receive, Msg}` or
  `{trace, Pid, receive, Msg, PamResult}`). The `from` is available
  to match specs via `c_from`, so a match spec conditioning on
  `c_from == clock_service` could classify these events distinctly
  -- but only if the consumer installs such a match spec at trace
  setup.

  Code path is stable: the explicit timeout-path trace emission has
  shipped since OTP 21.0 (commit `81a6adab69`, August 2017) and is
  present in every OTP version from 21 through the current 29.0-rc3
  master. Not a regression in OTP 28; a long-standing behaviour.

  The `erlang:trace/3` documentation describes the `'receive'` flag
  as "trace messages received by the process," which arguably should
  not include the after-N timeout path (no message is received from
  the mailbox there). The doc could clarify by either (a) excluding
  the timeout path from the description's scope, (b) explicitly
  noting that the timeout path also emits `'receive'` events with
  the literal atom `timeout` as message, or (c) recommending the
  match-spec-based disambiguation.

  **Recommended upstream patch:** documentation clarification on
  the `erlang:trace/3` page covering the `'receive'` flag. No
  behaviour change requested. Low risk; high clarity benefit for
  tool builders consuming trace events.

  **Tool-side workaround** (consumer concern, not rizer's): for any
  consumer that classifies receive events by message content,
  either (a) install a match spec at trace setup that emits a
  discriminator (via `c_from == clock_service` condition), or
  (b) accept the false-positive risk for the literal-`timeout`-atom
  case (rare in real protocols) and treat `'receive'` events with
  `Msg == timeout` as either the timeout path or a vanishingly-rare
  real receipt.

  **Reproduction:** the two test programs are not committed
  (ephemeral test artifacts under `/tmp/otp-trace-test/`). They are
  trivial enough to reconstruct from the description above; if a
  consumer in this repo ever needs to verify the behaviour against
  a different OTP version, commit a small `tests/realfixture` test
  along the same lines.
