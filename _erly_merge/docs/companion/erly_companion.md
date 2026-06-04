# erly_companion

Status: superseded (design history)

> **Note:** the operator-deployed model described in this doc was
> superseded by `erly-companion-beams` (`Status: ready (v0.1)`).
> The shipped companion bundles pre-compiled `.beam` blobs and
> delivers them to the peer at runtime via `code:load_binary/3`
> over RPC -- the delivery mechanism this doc's rationale section
> ruled out. See `docs/crates/erly-companion-beams.md` for the
> current design. This doc is preserved as design-decision history;
> the "Operator-deployed, not in-band loaded" section below
> documents the abandoned alternative and the reasoning that was
> ultimately weighed against deployment convenience.

Type: Erlang library (OTP application), not a Rust crate
Peer-OTP: 26.0+ (matches erly's peer-OTP floor per
`docs/stewardship/peer-otp-range.md`)

## What this library is

A small OTP-Erlang application that ships alongside the erly
toolbox and runs on the BEAM peers a erly-based tool wants to
manage. It hosts peer-side processes and helpers that complement
Rust-side functionality which cannot be expressed from outside
the BEAM -- principally the cleanup-on-disconnect mechanism
behind `erly-anchor` and key-iteration helpers for
`erly-cluster`'s ETS surface.

*Design note (superseded):* the pre-ship design required the
operator to deploy `erly_companion` explicitly onto the peer's
code path. The shipped design (`erly-companion-beams`) instead
bundles pre-compiled `.beam` blobs and delivers them at runtime
via `code:load_binary/3` over RPC. The rationale section at the
bottom of this doc records why in-band loading was originally
ruled out and the trade-offs that ultimately resolved in its
favour.

The Erlang source lives at
`crates/erly-companion-beams/companion/erly_companion.erl`;
the compiled `.beam` artifacts are bundled into
`erly-companion-beams` as `include_bytes!` constants. The Rust
side loads the companion onto the peer at runtime via
`code:load_binary/3` over RPC, then detects presence and version
through a single probe RPC and surfaces a typed
`CompanionError::NotInstalled` or `CompanionError::VersionMismatch`
when the deployment is missing or stale.

## Public API

Five exported functions on the `erly_companion` module, plus
the `anchor_action()` type used by the install / update RPCs.

### Types

```erlang
-type anchor_action() ::
    {uncover, Module :: atom()}
  | stop_tracer
  | {unregister_name, Name :: atom()}
  | {delete_ets, Table :: atom() | ets:tid()}
  | {apply, Module :: atom(), Function :: atom(), Args :: [term()]}.

-type anchor_error() ::
    not_distributed
  | {bad_action, anchor_action()}
  | {bad_args, term()}.

-type ets_error() ::
    {no_such_table, ets:tab()}
  | {bad_max, term()}.
```

`{uncover, Module}` reverts cover instrumentation for the named
module (`cover:uncover/1` or `cover:stop/1` as appropriate).
`stop_tracer` is the catch-all "tear down whatever tracer is
installed" -- `dbg:stop/0` plus `erlang:trace(all, false, [...])`
so any tracer regardless of which API installed it goes away.
`{unregister_name, Name}` is `erlang:unregister/1`.
`{delete_ets, Table}` is `ets:delete/1`. `{apply, M, F, ArgsList}`
is the typed escape hatch for shapes the closed variants do not
cover; the companion validates the tuple shape and that `M` /
`F` are atoms but does not vet the call's semantics.

### Functions

```erlang
%% Library version. Monotonically increasing integer; the Rust
%% side compares this against its compile-time minimum and
%% surfaces `CompanionError::VersionMismatch` when the peer is
%% below the floor.
-spec version() -> pos_integer().

%% Install an anchor: spawn a process that calls
%% `monitor_node(LocalNodeName, true)` and waits for either a
%% `{nodedown, LocalNodeName}` message or an explicit cleanup /
%% update message. Returns the pid of the spawned process.
-spec install_anchor(
    LocalNodeName :: node(),
    Actions :: [anchor_action()]
) -> {ok, AnchorPid :: pid()} | {error, anchor_error()}.

%% Replace the cleanup actions on a live anchor. Synchronous;
%% the anchor process acknowledges with `{anchor_reply, ok}`
%% once the new list is in place.
-spec update_anchor(
    AnchorPid :: pid(),
    Actions :: [anchor_action()]
) -> ok | {error, anchor_error() | noproc}.

%% Liveness probe. Returns `pong` if the anchor process replies
%% within the call's RPC timeout.
-spec ping_anchor(AnchorPid :: pid()) ->
    pong | {error, noproc | timeout}.

%% Run the registered actions synchronously and terminate the
%% anchor process. The reply confirms the actions have run (or
%% been skipped per the per-action timeout).
-spec cleanup_anchor(AnchorPid :: pid()) ->
    ok | {error, noproc | timeout}.

%% ETS key-iteration helper. Returns up to `Max` keys from the
%% table. Used by `erly-cluster::ets::first_keys` to walk ETS
%% keys without code-loading on the peer.
-spec ets_first_keys(
    Table :: ets:tab(),
    Max :: pos_integer()
) -> {ok, [term()]} | {error, ets_error()}.
```

The `install_anchor/2` reply carries the spawned process's pid;
the Rust side holds the pid as part of its `Anchor` handle and
addresses subsequent `update` / `ping` / `cleanup` RPCs to it
directly. `update_anchor/2` and friends are thin RPCs that send
the corresponding message and wait for the anchor's reply; the
companion library does not maintain its own registry of pids.

## Internal architecture

Four modules. Three are implementation; one is the OTP
application module that exists only to satisfy `.app.src`'s
`{mod, _}` entry.

- **`erly_companion`** -- the public API module. Each function
  in *Public API* lives here; the module is a thin facade over
  the anchor and ETS helper modules. Type specs are exported.
- **`erly_companion_anchor_proc`** -- the anchor process. A
  simple receive loop, not a `gen_server`: four message clauses,
  a defensive after-clause, no parent / supervisor relationship
  beyond the spawning RPC worker. The loop:

  ```erlang
  loop(LocalNodeName, Actions) ->
      receive
          {nodedown, LocalNodeName} ->
              run_actions(Actions);
          {update, From, NewActions} ->
              From ! {anchor_reply, ok},
              loop(LocalNodeName, NewActions);
          {cleanup, From} ->
              run_actions(Actions),
              From ! {anchor_reply, ok};
          {ping, From} ->
              From ! {anchor_reply, pong},
              loop(LocalNodeName, Actions)
      after 30000 ->
          case erlang:node() of
              'nonode@nohost' -> exit(distribution_down);
              _ -> loop(LocalNodeName, Actions)
          end
      end.
  ```

  The 30-second after-clause is defensive. `monitor_node/2`
  is the public OTP BIF for "tell me when the connection to
  that node goes away" -- the same mechanism `net_kernel` uses
  internally for its `nodedown` delivery -- so missing a
  `nodedown` is essentially impossible under healthy
  distribution semantics. The after-clause exists for the
  one degenerate case the public BIF cannot detect on its
  own: the *local* node losing its distribution identity
  (e.g., operator `net_kernel:stop()`), at which point the
  monitor reference becomes meaningless and the anchor must
  exit so it does not linger as an orphan. 30 seconds is a
  trade-off: short enough that an orphaned anchor does not
  sit indefinitely after a `net_kernel:stop()`, long enough
  that the after-clause does not dominate observability on
  the peer. Operators tracking anchor count via
  `length(processes())` see a clean drop within half a
  minute of distribution going down.

  `run_actions/1` is also the `terminate`-equivalent path
  -- it runs on the nodedown branch and on `cleanup`. It
  walks the action list with a per-action `try`-with-timeout
  (5 seconds, hard-coded for v0.1, mirrored by the
  erly-anchor contract). The shape is roughly:

  ```erlang
  run_actions(Actions) ->
      lists:foreach(fun run_one/1, Actions).

  run_one(Action) ->
      try
          {Pid, Ref} = spawn_monitor(fun() -> do_action(Action) end),
          receive
              {'DOWN', Ref, process, Pid, normal} -> ok;
              {'DOWN', Ref, process, Pid, Reason} ->
                  logger:warning("erly_companion action ~p failed: ~p",
                                 [Action, Reason])
          after 5000 ->
              exit(Pid, kill),
              receive {'DOWN', Ref, process, Pid, _} -> ok end,
              logger:warning("erly_companion action ~p timed out",
                             [Action])
          end
      catch
          Class:Reason:Stack ->
              logger:warning("erly_companion action ~p raised ~p:~p~n~p",
                             [Action, Class, Reason, Stack])
      end.
  ```

  The `spawn_monitor` + `kill`-on-timeout pattern is what
  lets us enforce the timeout cleanly: a hanging action runs
  in a child process the anchor can shoot, so the anchor
  itself never blocks past the per-action budget. An action
  that throws is caught at the outer `try` and logged via
  `logger`; the next runs. The anchor does not retry.

- **`erly_companion_ets_helper`** -- functions only, no
  process. `ets_first_keys/2` calls `ets:first/1` then
  `ets:next/2` up to `Max` times, returning the prefix.
  Bounded so a misuse on a multi-million-row table cannot hang
  the RPC worker indefinitely. Errors surface as
  `{error, {no_such_table, Tab}}` or `{error, {bad_max, _}}`.

  Concurrency stance: the helper does **not** call
  `ets:safe_fixtable/2`. Per the `ets` documentation
  (`~/github/erlang/otp/lib/stdlib/src/ets.erl:172-176,
  619-654`), concurrent insertions / deletions during
  unfixed `first/1` + `next/2` traversal can cause objects
  to appear more than once or to be missed entirely. The
  helper accepts this -- the use case is "give me a sample
  of keys for diagnostic purposes," not "give me a
  perfectly consistent snapshot." Callers needing exact
  semantics should accept the responsibility of bracketing
  the call with their own `safe_fixtable(Tab, true)` /
  `safe_fixtable(Tab, false)` pair via an `{apply, ets,
  safe_fixtable, [Tab, true]}` companion action -- though
  a dedicated `ets_first_keys_safe/2` is the cleaner shape
  if this becomes a recurring ask (Open question 4).
- **`erly_companion_app`** -- the OTP application callback
  module. `start/2` returns `{ok, self()}` and `stop/1` returns
  `ok`. The library has no supervised processes by default;
  anchors are spawned on-demand by RPC workers and own their
  own lifecycle.

## Peer-OTP compatibility

Minimum peer OTP: 26.0 (matches the project floor in
docs/stewardship/peer-otp-range.md).

BIFs used by the companion library:

- erlang:monitor_node/2,3 -- stable since early OTP. Used by the
  anchor process.
- erlang:spawn_monitor/3 -- stable. Used for per-cleanup-action
  isolation in the anchor's run_actions/1.
- erlang:unregister/1, ets:delete/1 -- stable; raise badarg on
  missing target which run_actions/1 catches.
- ets:first/1, ets:next/2 -- stable. Used by ets_first_keys/2.
  Note: dirty reads on tables with concurrent writes; consumers
  wanting consistency need safe_fixtable/2 (currently NOT used;
  Open question Q4).
- cover:uncover/1 -- cover module API; available across the peer-
  OTP range. The cover:bump/5 instrumentation function used by the
  classic form-patch path is OTP-version-specific; the modern
  shape (OTP 27+) uses counters:add(persistent_term:get({cover, Mod}),
  Index, 1). erly-erl-rewrite emits the modern shape; older OTP
  consumers pre-load a shim if needed.

The companion library does NOT use BIFs that have signature drift
across the supported OTP range. New BIFs introduced after OTP 26
(e.g., code:set_coverage_mode/1, code:get_coverage/2 in OTP 27)
are NOT used by the companion; they're called via erly-cover-blocking
on the peer if the peer supports them. The companion's job is
limited to cleanup + ETS helpers; cover-mode management is the
caller's concern.

Companion library version vs peer OTP version: independent. Bumping
the companion library version signals a wire-protocol or function-
signature change between Rust side and companion side; it does NOT
imply OTP-version constraints. The peer-OTP floor moves independently
based on which BIFs the companion's implementation chooses to call.

## Build and deployment

The library lives at `companion/erly_companion/` in this
repository with the rebar3 layout:

```text
companion/erly_companion/
  rebar.config
  src/
    erly_companion.app.src
    erly_companion.erl
    erly_companion_anchor_proc.erl
    erly_companion_ets_helper.erl
    erly_companion_app.erl
  test/
    erly_companion_SUITE.erl
    erly_companion_anchor_SUITE.erl
    erly_companion_ets_SUITE.erl
```

### Build

```text
cd companion/erly_companion
rebar3 compile
```

The compiled `.beam` files land in `_build/default/lib/erly_companion/ebin/`.

### Including as a dependency

Three supported shapes:

1. **rebar3 dep, git source:**

   ```erlang
   {deps, [
       {erly_companion,
        {git, "https://github.com/<owner>/erly.git",
         {branch, "main"}},
        [{subdir, "companion/erly_companion"}]}
   ]}.
   ```

2. **mix.exs dep, git source:**

   ```text
   {:erly_companion,
    git: "https://github.com/<owner>/erly.git",
    sparse: "companion/erly_companion",
    branch: "main"}
   ```

3. **Raw `.beam` deployment.** Copy
   `_build/default/lib/erly_companion/ebin/*.beam` and
   `erly_companion.app` onto a directory on the peer's code
   path. For most operator setups this is part of the release
   tarball the peer boots from.

### Path expectations

The library needs to be on the peer's code path before the
node accepts dist connections from a erly tool that calls
`Anchor::install`. `code:which(erly_companion)` returning
anything other than `non_existing` is the necessary and
sufficient check the Rust side performs via the version probe.

## Version contract

`erly_companion:version/0` returns a positive integer that
increases monotonically with releases. The Rust side
(`erly-anchor`) has a compile-time `MIN_COMPANION_VERSION` and
compares the peer's report against it on every
`Anchor::install`. Mismatches surface as
`CompanionError::VersionMismatch { peer, expected_min }`.

Semver in spirit:

- **Major-equivalent bump.** Breaking change to an exported
  function's name, arity, return shape, or to the `anchor_action`
  variant set. Operator must redeploy and Rust-side consumers
  must bump their dependency.
- **Minor-equivalent bump.** Additive: a new exported function,
  a new `anchor_action` variant. Old Rust-side consumers continue
  to work without redeploy.
- **Patch-equivalent bump.** Internal fixes -- bug fixes in
  `run_actions/1`, improved error reasoning, performance work
  -- with no change to the exported contract.

The integer is opaque to consumers beyond the comparison. We do
not encode major.minor.patch in it; `erly-anchor`'s
`MIN_COMPANION_VERSION` simply tracks the floor that the Rust
crate's wire-shape assumptions require.

## Test discipline

Two layers, both required for v0.1 ready.

### Common Test (CT) suites in the library

`test/erly_companion_SUITE.erl` -- module-level: version probe
returns the expected integer; install / update / ping / cleanup
on a stubbed local node go through the public API.

`test/erly_companion_anchor_SUITE.erl` -- anchor-process
behaviour: spawns an anchor with a recorded-action set, sends
each of the four message kinds, asserts the replies; covers the
nodedown branch by `erlang:disconnect_node/1` on a
`peer:start/1` short-lived node; covers the after-clause by
faking distribution-down (running the test on `nonode@nohost`
and asserting `exit(distribution_down)`); covers `run_actions/1`
per-action timeout by including a deliberately-hanging `apply`
action and asserting it is skipped without blocking the next.

`test/erly_companion_ets_SUITE.erl` -- ETS helper: small table
returns all keys; large table (configurable, default 100k rows)
returns exactly `Max` keys without copying the whole table; bad
table name returns the typed error.

Run with:

```text
cd companion/erly_companion
rebar3 ct
```

### Cross-language integration tests

The Rust side's `erly-anchor::tests/realotp.rs` (and any future
erly crate that depends on `erly_companion`) uses
`erly_otp_harness::OtpFixture` to boot an ephemeral peer with
the companion library's `.beam` files on its code path. The
harness compiles the library via `rebar3 compile` once per
workspace test run and points the fixture's `-pa` at the
resulting `ebin/`. The Rust-side tests then drive the public
API end-to-end: install an anchor with a `DeleteEtsTable`
action, drop the connection, reconnect, assert the table is
gone.

The cross-language test is the live differential for the
contract this library declares: it pins the wire shape against
real OTP rather than against our own model.

## Out of scope

### Out of domain

Permanent, principled scope cuts.

- **Application-level OTP behaviour.** This library is a set
  of utility hooks the Rust side calls into; it is not a
  framework, not a `gen_server` skeleton, not an event bus.
  An operator who wants OTP framework features wires the
  companion into their own supervision tree as a leaf dep.
- **In-band code load / hot-swap.** The companion does not
  load code, push code, or facilitate `code:load_binary/3`
  for the erly tool. The library is operator-deployed; that
  trust boundary is by design.
- **Authentication / authorization.** The companion defers to
  the dist cookie. Any peer that has completed the dist
  handshake is permitted to call the library's exported
  functions. There is no per-call auth layer.
- **Async runtimes.** The library is Erlang; the BEAM is the
  runtime. No tokio analogue, no callback registration with
  a foreign event loop.
- **Generic RPC server.** `rex` already handles arbitrary
  `rpc:call/4`. The companion exists for the specific hooks
  `rex` cannot provide (peer-side processes that outlive the
  RPC worker, helpers that need shared utility code on the
  peer).

### Deferred (with engineering reason)

- **Hot-reload of anchor configurations across version
  upgrades.** A live anchor surviving a hot-code-reload of
  the companion library itself -- and continuing to accept
  the new version's action variants -- is the natural
  follow-on. *Engineering reason:* the safe-reload contract
  for processes spawned via `proc_lib`-style helpers without
  a supervisor parent depends on the broader HCR-safety
  primitives that downstream HCR safety analyzers (e.g.
  a future HCR-safety analysis layer) will provide. v0.1's
  `update_anchor/2` is sufficient for swapping actions on a
  running anchor without restart; a full hot-reload story
  for the companion's own code lands when that HCR-safety
  layer surfaces. Until then, operators redeploying the
  companion cycle the anchors they care about.
- **Peer-side `monitor_nodes` forwarder.** *Tool-builder
  test:* a erly-side tool that wants to observe a peer's
  `nodes()` / `monitor_nodes` view -- the cluster as the
  peer sees it, not as we see it through our own direct
  connections. *Engineering reason:* the peer-side bit is
  small (a `gen_server` calling
  `net_kernel:monitor_nodes(true, [{node_type, all}])` and
  forwarding the resulting messages to a erly-side
  mailbox via direct `Pid ! Msg` over dist). The Rust-side
  half (subscribing, decoding) lives in erly-node-blocking /
  erly-anchor's space. Lands when the erly-side consumer
  for this composition surfaces; see `erly-node-blocking`'s Open
  question 13.
- **Application controller helpers.** *Tool-builder test:*
  a tool that needs to query
  `application:which_applications/0`,
  `application:get_env/2`, or trigger a controlled
  `application:start/2` on the peer. *Engineering reason:*
  the surface is well-defined (these are stable OTP APIs),
  but the right shape for the wrapper depends on what the
  consumer wants to *do* with the result -- summarised in
  one tuple, streamed as separate fields, joined with
  per-app metadata. Lands when a consumer surfaces with a
  concrete workload.
- **Code-load coordination helpers.** *Tool-builder test:*
  a tool that wants to push a `.beam` to the peer's code
  path and load it with proper HCR-safety semantics
  (purge old, load new, suspend / resume processes that
  use the module). *Engineering reason:* the right
  surface depends on the HCR safety analyzer API
  (a future HCR-safety analysis layer), which is itself
  anticipated. Hand-rolling a `code:load_binary/3`
  helper today would prejudice that design. The companion
  is the natural deployment surface for these helpers
  once that layer ships.
- **Trace setup helpers.** *Tool-builder test:* a tool
  that wants to install a `dbg`-style tracer with
  `trace_pattern` match-specs without hand-encoding the
  match-spec ETF from the Rust side. *Engineering reason:*
  the match-spec design space is large and the right
  helper shape depends on what `erly-trace-blocking` ends up
  offering. Premature wrapping here would prejudice that
  design.
- **Health-check endpoint.** *Tool-builder test:* a
  `erly_companion:health/0` returning peer-side load
  metrics (run queue length, memory, scheduler usage)
  for the erly-side consumer to monitor. *Engineering
  reason:* small to add, but the right field set depends
  on the consumer's monitoring stack -- a generic
  `erlang:statistics/1` dump is the obvious shape, but
  most consumers want a curated subset. Lands when a
  consumer surfaces with a concrete monitoring need.

## Definition of done for v0.1

- All five public functions implemented in `erly_companion.erl`
  with type specs and docstrings on every export.
- The anchor process loop covers all four message clauses
  (`nodedown`, `update`, `cleanup`, `ping`) plus the
  defensive after-clause; each is exercised by a CT case.
- `run_actions/1` implements per-action 5-second timeout with
  skip-on-failure; the CT case for the hanging action proves
  the next action still runs.
- `ets_first_keys/2` tested with a small table (returns all
  keys), a large table (returns exactly `Max`), and an
  invalid table reference (typed error).
- `rebar3 compile` cleans with no warnings under the pinned
  peer-OTP floor.
- `rebar3 ct` passes all three suites locally.
- Documentation comments (`-doc`) on every exported
  function and on each `anchor_action` / `anchor_error` /
  `ets_error` type.
- `erly-anchor`'s `tests/realotp.rs` boots an OtpFixture
  with this library on the code path and the cross-language
  scenarios pass.

## Trust model

The library is operator-deployed; the operator trusts the
source they built and the deployment path they used to place
the `.beam` files on the peer. The dist cookie remains the
authentication boundary on the wire.

Defence in depth: a peer cookie-authenticated to a target node
can call `erly_companion`'s exported functions, but the
exported surface is small and typed -- an attacker with the
cookie already has `rpc:call/4` to every loaded module on the
peer, so the companion exposes nothing they could not reach
through `rex`. The action runner's per-action timeout and
skip-on-failure semantics constrain the blast radius of
malformed action lists; the closed `anchor_action` variant set
means the only path to arbitrary code execution is the
explicitly-named `{apply, M, F, Args}` variant, which is
loudly documented.

Same-access caveat applies: the user attacking themselves is
out of scope. A malicious companion implementation could
ignore actions or run different ones; that is the same threat
model as a malicious `application:start/1` handler in any of
the operator's own code -- out of scope per the project's
trust model.

## Open questions

1. **OTP-version-conditional code.** The supported peer-OTP
   floor is 26.0; newer releases have additional `maps` and
   `sets` features (`sets:from_list/2` options, `maps:groups_from_list/2`)
   that would let parts of the action runner read more
   cleanly. v0.1 sticks to the baseline so the same `.beam`
   files load on every supported peer. Revisit if the peer-
   OTP floor moves or if a specific helper genuinely needs
   the newer surface.
2. **Anchor process monitoring its caller.** v0.1 relies on
   `monitor_node/2` alone for `nodedown` detection. An
   alternate "the anchor also monitors the RPC worker's
   process identity for additional safety" mode would catch
   the (theoretically impossible) case where the dist
   channel stays up but the consumer's identity has
   silently changed. Not earned at v0.1; `monitor_node` is
   the documented public BIF and the cost of the additional
   monitor is not justified by a known failure mode.
3. **Per-action timeout configuration.** v0.1 hard-codes 5
   seconds per action in `run_actions/1`. A configurable
   per-action timeout (sent as part of the action tuple, or
   as a separate parameter to `install_anchor/2`) would
   let consumers tune for known-slow cleanup (large
   `cover:uncover/1` over a big module set). Trigger: a
   erly-side consumer surfaces a workload where 5 seconds
   is too short. Best-effort vs strict semantics should be
   re-examined at the same time -- a long action may still
   complete; a "best-effort vs strict" mode may earn its
   place alongside the timeout knob.
4. **`ets_first_keys_safe/2`.** v0.1's `ets_first_keys/2`
   does not call `ets:safe_fixtable/2`, so concurrent
   modifications during traversal can cause duplicate or
   missed keys. A `_safe` variant that brackets the
   traversal with `safe_fixtable(Tab, true)` /
   `safe_fixtable(Tab, false)` would give consumers
   stronger consistency at the cost of holding the table
   fixed for the call's duration. Trigger: a erly-side
   consumer surfaces a workload where the diagnostic-
   sampling semantics are insufficient.
5. **`erly_companion_ets_helper` consolidation.** v0.1
   carries the ETS helper as its own module. Folding the
   single function into `erly_companion.erl` is tempting
   on simplicity grounds (it is one function plus its
   error handling), but a dedicated module gives the
   future ETS helpers (range queries, filter / map, the
   `_safe` variant from Open question 4) somewhere
   coherent to land. Keep the module as-is for v0.1; the
   seam earns its keep when a second helper lands. If we
   reach a steady state with one helper and no other ones
   in flight, the consolidation question is worth
   revisiting.

## Notes on design choices

Four load-bearing decisions, surfaced because the alternatives
are tempting:

- **Operator-deployed model (abandoned alternative).** The
  original design required the operator to deploy `erly_companion`
  explicitly onto the peer's code path, ruling out in-band
  `code:load_binary/3` delivery on the grounds that: loading code
  on a remote node is its own trust decision (the operator who has
  not authorised that code is now running it); it carries
  version-skew risk against the supported OTP range; and it makes
  hot-code-reload semantics on the peer the Rust side's problem
  instead of the operator's. The shipped design (`erly-companion-
  beams`) concluded that deployment convenience and the "no BEAM
  build toolchain required on the peer" consumer profile outweigh
  these concerns for the declared trust model -- the companion is
  delivered only to peers the tool already has an authenticated
  dist connection to, so trust is already established at the
  cookie layer.
- **Simple receive loop, not `gen_server`.** The anchor's
  surface is four message clauses and a defensive after-clause;
  the loop is trivially auditable in its current form. A
  `gen_server` would add a behaviour callback module, an
  `init/1`-driven state record, a `handle_info/2` dispatch,
  and the OTP supervision wiring that the spawning RPC worker
  does not own. None of that buys correctness here; the loop
  is small enough to read end-to-end and the message contract
  is fixed. If the surface grows beyond what a flat receive
  loop can carry without obscuring intent, `gen_server` earns
  its place.
- **`monitor_node`-based detection, not link-to-controller.**
  Linking the anchor to the dist controller pid would deliver
  cleanup on the controller's exit, but the dist controller is
  an `erts_internal`-flavoured implementation detail; its pid
  is not part of OTP's stable contract, and finding it requires
  poking at internal data structures. `monitor_node/2` is the
  documented public BIF for "tell me when the connection to
  that node goes away," and OTP's own `net_kernel` relies on
  the same mechanism for its `nodedown` notification. Using
  the public BIF avoids the version-skew risk and the
  `erts_internal`-coupling.
- **Typed `anchor_action`, not free-form MFA.** The companion
  could accept a single `{apply, M, F, Args}` shape and call it
  done -- every cleanup that has ever existed is some MFA. We
  picked five typed variants plus the `apply` escape hatch
  because the typed variants document intent at the call site,
  let the action runner specialise (`stop_tracer` runs both
  `dbg:stop/0` and the trace BIF teardown in one shot rather
  than relying on the caller to chain them), and constrain the
  validation surface (each variant has a fixed shape; the
  generic `apply` is the only place the runner has to trust
  unstructured input). The escape hatch is loudly documented:
  the MFA runs on the peer with whatever permissions the
  companion library has, and consumers using `apply` own the
  safety of what they invoke.

## Cross-doc reference: erly-node-blocking

The companion library is **independent** of `erly-node-blocking`.
`erly-anchor` is the main Rust-side consumer today; future
consumers may include `erly-node-blocking`-based tools that want
peer-side helpers (ETS introspection, peer-side
`monitor_nodes` forwarding -- see *Deferred* above and
`erly-node-blocking`'s Open question 13). Neither side requires the
other: a erly-node-blocking operating without the companion is
fully supported, and the companion deployment makes sense
independent of whether the erly-side caller uses
`erly-node-blocking`'s lifecycle surface or `erly-erldist-blocking`
directly. The boundary is the wire (dist messages,
cookie-authenticated, defined by the protocol crates).
