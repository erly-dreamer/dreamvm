# Upstream issues

Findings worth filing against upstream projects (OTP, rebar3, etc.)
surfaced while building erly. An entry stays here even after the
upstream issue is filed (with the link) so we keep an audit trail;
entries are pruned only when the underlying issue is fixed *and*
the fix has shipped in a release we support.

Each entry: title, project / module, found while, status, body.
Status is `noted` (not yet filed), `filed: <url>` (open upstream),
or `fixed: <release>` (merged + shipped).

---

## OTP `pg`: `which_groups` non-empty-groups invariant is local-only

- **Project / module:** `erlang/otp`, `lib/kernel/src/pg.erl`
- **Found while:** building `erly-pg`.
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

## EPMD `verify_utf8` counts the tag byte in `PORT2_REQ`, giving an effective name cap of 254 chars instead of 255

- **Project / module:** `erlang/otp`, `erts/epmd/src/epmd_srv.c`
- **Found while:** building `erly-epmd` encode validation.
- **Status:** noted
- **Body:**

  The `ALIVE2_REQ` handler (`epmd_srv.c` around line 1378) passes the
  exact `namelen` to `verify_utf8`. The resulting `nsz = namelen` is
  checked against `255 < nsz`, so the effective cap is 255 chars as
  documented.

  The `PORT2_REQ` handler does `name = &buf[1]` (advances the pointer
  past the tag byte), but then calls `verify_utf8(name, bsize, 0)`
  passing `bsize`, which is the full frame body size and still includes
  the tag byte. Inside `verify_utf8` the byte count starts from zero and
  increments while scanning the UTF-8 sequence; the surplus byte causes
  it to return `nsz = namelen + 1`. The same `255 < nsz` guard then
  fires when the name is exactly 255 chars, so the effective cap for
  `PORT_PLEASE2_REQ` is 254, not 255.

  The asymmetry between the two handlers is unintentional -- both are
  documented as accepting names up to `MAXSYMLEN` chars, and there is no
  reason a name accepted by `ALIVE2_REQ` should be rejected by
  `PORT_PLEASE2_REQ`. The fix would be to pass `bsize - 1` (or
  equivalently `namelen`) to `verify_utf8` in the `PORT2_REQ` handler,
  matching the `ALIVE2_REQ` call.

  Tool builders querying epmd for a 255-char node name will receive no
  `PORT2_RESP`; the connection closes silently. The error is not
  distinguishable at the protocol level from "node not registered."

  **Recommended upstream patch:** change `verify_utf8(name, bsize, 0)`
  in the `PORT2_REQ` handler to `verify_utf8(name, bsize - 1, 0)` (or
  use `namelen` directly, as the `ALIVE2_REQ` path does).

---

## OTP `'receive'` trace: timeout-path event indistinguishable from real `timeout` consumption

- **Project / module:** `erlang/otp`, ERTS trace machinery
  (`erts/emulator/beam/emu/msg_instrs.tab`,
  `erts/emulator/beam/jit/beam_jit_common.cpp`,
  `erts/emulator/beam/erl_trace.c`)
- **Found while:** investigating a false-negative report from the
  a downstream `erly-trace-engine` Msg011 heuristic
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
  shipped since OTP 21.0 and is present through OTP 29.0.1. Not a
  regression in OTP 28; a long-standing behaviour.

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

  **Status update (absorbed in foundation):** erly now handles the
  disambiguation at the foundation tier. `erly-trace-events`
  surfaces a typed `ReceiveMessage` enum with three variants:
  `Consumed(Term)`, `TimeoutBranch`, and `UndiscriminatedTimeoutAtom`.
  `erly-trace-blocking` installs an `erlang:trace_pattern('receive',
  [{['$1','_','_'],[],[{message,'$1'}]}], [])` match spec whenever a
  recipe enables the `'receive'` flag; the spec binds the trace-arg
  Node and emits it as the 5th element of receive trace events. The
  decoder classifies any event with `Node == atom("clock_service")
  AND Msg == atom("timeout")` as the after-N timeout-branch case
  (100% precise -- the AND-Msg condition rules out the only other
  `am_clock_service` source path, time_offset monitors at
  `erts_emulator/beam/erl_proc_sig_queue.c:2497` which emit
  `{'CHANGE', Ref, time_offset, ..., NewOffset}` messages, never
  the bare atom `timeout`).

  Traces captured *without* erly-trace-blocking's match-spec setup
  (external tools using `dbg`, `recon`, or hand-rolled
  `erlang:trace/3` calls) carry the 4-element wire shape and
  remain ambiguous when `Msg == atom("timeout")`. The typed
  `UndiscriminatedTimeoutAtom` variant makes this explicit;
  consumers apply policy.

  The OTP-side doc patch is still worth filing as a clarification
  -- this is "the erly foundation absorbs the footgun for
  consumers using our tracing path, but the underlying contract
  remains ambiguous for everyone else."

  **Reproduction:** the verification test programs are not
  committed (ephemeral artifacts under `/tmp/otp-trace-test/`).
  Trivial to reconstruct: install the bind-Node match spec and
  emit Node as PAM; after-N timeout shows `Node == clock_service`,
  all other receives show the real node atom. See
  `crates/erly-trace-events/tests/unit_tests.rs` for the typed
  decoder coverage that codifies the discriminator.

---

## Dialyzer `erl_bif_types`: `erlang:rem/2` claims `non_neg_integer()` return

- **Project / module:** `erlang/otp`, `lib/dialyzer/src/erl_bif_types.erl`
- **Found while:** building an arg-aware BIF refinement table
  on top of `erly-types`'s ctx-threaded lattice.
- **Status:** noted
- **Body:**

  Dialyzer's `erl_bif_types:type(erlang, rem, 2, ...)` classifies the
  return as `non_neg_integer()` regardless of operand types. This is
  wrong for negative dividends:

  ```
  1> -7 rem 3.
  -1
  ```

  The Erlang reference for `Operator: Integer1 rem Integer2` says
  "Integer remainder of `Integer1` divided by `Integer2`. The sign
  of the result is the same as the sign of `Integer1`." So the
  correct lattice classification is `integer()`, not
  `non_neg_integer()`.

  A prior-art hand-written override mirrored the dialyzer entry
  and inherited the bug. The `erly-types-stdlib` arg-aware table
  fixed this to `integer()`.

  This is dialyzer's bug, not OTP runtime's. Worth filing against
  the erl_bif_types module when there's an opportunity; the fix is
  one-line. The correctness improvement is independent of
  the upstream fix landing -- it just stops mirroring the buggy
  classification.

---

## OTP `erlang:process_info/2` type spec omits `time_offset` monitor tag

- **Project / module:** `erlang/otp`, `erts/preloaded/src/erlang.erl`
- **Found while:** building `erly-process-info`.
- **Status:** noted
- **Body:**

  The type spec for the `monitors` key in `erlang:process_info/2`
  (at `erlang.erl:8420-8422`) declares the monitor tag as
  `process | port`:

  ```erlang
  {monitors,
   [{process | port, Pid | {RegName, Node :: node()}}]}
  ```

  The runtime implementation in `erl_bif_info.c:1830-1838` also
  emits a third tag, `time_offset`, for processes that hold a
  `time_offset` monitor (created via
  `erlang:monitor(time_offset, clock_service)`):

  ```c
  case ERTS_MON_TYPE_TIME_OFFSET:
      m_type = am_time_offset;
      break;
  ```

  Line 1847: `t = TUPLE2(hp, m_type, pid)` produces
  `{time_offset, clock_service}` where `clock_service` is an atom.

  The spec should include `time_offset` in the tag union. The
  current spec causes Dialyzer to consider `time_offset` an
  impossible tag in code that pattern-matches on the `monitors`
  proplist value.

## OTP `inet_tls_dist:check_ip/1` uses `sockname` twice (should be `peername`)

In `lib/ssl/src/inet_tls_dist.erl::check_ip/1` (lines 717-728 at
the inspected revision), the function calls `inet:sockname(Socket)`
twice -- once intending the local IP and once intending the peer
IP. Both calls return the server's local address, so the
`mask(IP, Netmask) =:= mask(PeerIP, Netmask)` comparison is always
true. The second call should be `inet:peername(Socket)`. The
effect is that `check_ip = true` provides no actual subnet
filtering on the acceptor side; any peer can connect regardless of
subnet.

Verified at the inspected OTP revision; likely present across all
supported OTP versions. `erly-erldist-tls-blocking` implements
`check_ip` correctly (uses `peer_addr.ip()` from
`TcpListener::accept`), so the crate is not affected; this is a
report to file upstream.

## OTP `erl_internal:guard_bif/2` lists a phantom `is_integer/3`

`lib/stdlib/src/erl_internal.erl` (line 89 at the inspected revision)
contains `guard_bif(is_integer, 3) -> true;`. There is no `is_integer/3`
BIF -- `is_integer` exists only at arity 1 (a type test). The arity-3
entry reads like a long-standing typo (a sibling such as `is_record/3`
was likely intended). It is effectively harmless: no real call site
produces `is_integer/3`, and classifying such a call as a guard test
only affects guard-test detection, never runtime behaviour.

Surfaced while porting `erl_lint:is_guard_test/1` for
`erly-erl-rewrite`'s `guard.rs`, which mirrors the table faithfully and
therefore carries the same phantom entry (documented inward in
`docs/upstream-footguns.md`). A one-line OTP fix would remove or correct
the entry; we keep ours byte-faithful until upstream changes it.
