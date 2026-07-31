# erly-anchor

Status: ready
Release: v0.1
Layer: 6 (depends on `erly-symbols`, `erly-erldist`,
`erly-erldist-blocking`, `erly-rpc`)
Peer-OTP: 26.0+ (default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

A peer-side cleanup-on-disconnect primitive. A tool builder
installs an `Anchor` on a connected BEAM peer with a list of
typed cleanup actions; when the dist channel drops -- for any
reason, including `kill -9` of the caller, network breakage,
or orderly shutdown -- a small companion-side process detects
the loss and runs the registered actions. The class of bug this
solves is "the caller died holding cluster state and left
cover-instrumented modules running / tracers attached / ETS
tables claimed."

The mechanism is `erlang:monitor_node/2` on the peer side. The
companion-side anchor process calls `monitor_node(LocalNode,
true)` for the caller's claimed local node identity; when the
distribution connection drops, OTP delivers `{nodedown,
LocalNode}` to the anchor mailbox, the anchor runs its actions
synchronously, and exits. No reliance on finding the dist
controller pid (which is `erts_internal`-flavoured); no link to
the connection process. The contract is the same one OTP itself
exposes to user code via `net_kernel`'s `nodedown` notification.

Two precision points on the BIF, both surfaced from
`erts/preloaded/src/erlang.erl:4812-4842`:

- If the connection to `LocalNode` is not yet established when
  `monitor_node(LocalNode, true)` is called, the BIF attempts to
  create the connection. The companion-side `install_anchor`
  RPC, however, is invoked over the very dist channel that is
  the monitor target -- so by the time the anchor process runs,
  the connection is by construction up. The "no connection
  yet" failure mode is the BIF's general contract, not a path
  this crate reaches.
- `{nodedown, Node}` delivery from `monitor_node/2` is **not**
  ordered with respect to other link or monitor signals from
  the same node. The companion-side anchor process owns no
  other links or monitors against the caller, so the
  ordering caveat does not materialise here -- the anchor's
  mailbox sees only `{nodedown, _}` plus its own
  control-plane messages from `update_anchor` and
  `cleanup_anchor` (which originate locally, not from the
  caller's node). The richer-reason `net_kernel:monitor_nodes/1`
  surface (which carries `nodedown_reason => connection_closed
  | net_tick_timeout | ...`) is not used; the anchor does not
  need to distinguish how the connection died, only that it
  did.

The peer-side companion process is implemented in
`erly_companion`, a small Erlang library this crate calls via
`erly-rpc`. The compiled `.beam` payloads for the companion
library ship in the sibling `erly-companion-beams` crate as
`include_bytes!()` constants -- one per supported peer-OTP
major. `Anchor::install` queries the peer's OTP major via
`erlang:system_info(otp_release)`, picks the matching .beam,
loads it via `code:load_binary/3` over rpc, and only then
proceeds with the install. The peer does not need a build
toolchain, a rebar3 dep, or any pre-deployed Erlang library;
anchor brings its own companion.

For callers that want rebar3 / mix.exs integration instead
(option (b) in `erly-companion-beams.md`'s "Why bundling"
section), the `.erl` source remains the same -- a future
extension can publish the standalone OTP application from the
same source tree.

This is a lifecycle-oriented crate, single-crate per
ADR 0017's guidance: crates whose value-add is *lifecycle*
(a peer-side process, a monitor subscription, an action
runner) stay single-crate. The sans-io / -live split
does not apply -- the value-add is the lifecycle contract with
the peer-side process, not BIF wrapping. The same shape sits
alongside `erly-trace-blocking` and `erly-msacc-blocking`.

Anchor is a generic building block for any Rust-side process
that wants peer-side cleanup-on-disconnect semantics, not just
tools. Examples: a coverage tool that doesn't want orphaned
instrumentation if it dies; a tracer that wants peer-side
tracing stopped when it disconnects; a distributed lock holder
that wants the lock released on connection failure; a cache
writer that wants its claim cleared on failure. Anywhere a
long-running Rust-side service holds remote-side state whose
lifetime should be bounded by the dist channel, anchor is the
primitive that closes the loop.

Tool builders reach for this crate when they need:

- A safety harness under any of the live-node adapter wrappers
  that mutates peer-side state: cover, tracer, ETS,
  registered names. The wrapper's `Drop` runs the cleanup
  RPC on the graceful path; the anchor covers `kill -9`.
- A long-running tool (CI soak harness, observability agent,
  cluster control plane) that wants its remote-side
  footprint to evaporate when the tool dies.
- A composable cleanup primitive across multiple concurrent
  remote modifications: each modification registers its own
  `CleanupAction`, all run if the connection drops.

Reference:

- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  `monitor_node/2` -- the BIF the companion-side anchor uses
  to subscribe to `{nodedown, _}` for the caller's node
  identity. Documented contract: the receiving process gets
  `{nodedown, Node}` when the connection closes for any
  reason.
- `~/github/erlang/otp/lib/kernel/src/net_kernel.erl`: the
  reference implementation of `nodedown` delivery; the
  companion-side mailbox loop mirrors its handler shape.

## Scope

A single connection-owning handle, a typed `CleanupAction`
enum covering the recurring shapes, five methods (`install`,
`update`, `ping`, `cleanup_now`, `dismiss`), and a typed error.
The wire-shape protocol with the companion library is fixed at
v0.1; the companion library's version is checked on install.

### Public surface

```text
pub struct Anchor<'a, A: erly_erldist::Adapter> {
    // Holds the peer-side anchor pid, the (rpc, adapter)
    // borrows, and the connection's claimed local node name.
}

pub enum CleanupAction {
    /// Revert erly's *form-patch* coverage instrumentation for
    /// one module via
    /// `erly_companion:cover_uncover(Module, OriginalBeam)`:
    /// reload the captured original `.beam` bytes and erase the
    /// `{cover, Module}` `persistent_term` counter ref.
    /// Deliberately not a call into OTP's `cover` module --
    /// `cover` has no per-module uncover at any arity and
    /// `cover:stop/1` takes a node, not a module
    /// (`docs/upstream-footguns.md`).
    CoverUncover { module: Atom, original_beam: Vec<u8> },
    /// `code:set_coverage_mode(none)` -- turn off OTP's
    /// *native* coverage (OTP 27+). Node-global rather than
    /// per-module, so one action reverts every module and the
    /// variant carries no module atom. On a pre-27 peer the
    /// companion degrades it to a no-op.
    SetCoverageModeNone,
    /// `dbg:stop/0` plus `erlang:trace(all, false, [...])`.
    /// Tears down any tracer state regardless of which API
    /// installed it.
    StopTracer,
    /// `erlang:unregister/1` for the named registration.
    UnregisterName(Atom),
    /// `ets:delete/1` for the named table.
    DeleteEtsTable(Atom),
    /// Generic last-resort MFA. The companion validates
    /// shape but not semantics; callers using `Apply`
    /// own the safety of what they invoke.
    Apply { module: Atom, function: Atom, args: Vec<Term> },
}

impl<'a, A: erly_erldist::Adapter> Anchor<'a, A> {
    /// Install an anchor on the peer. Queries the peer's OTP
    /// major, picks the matching `.beam` from
    /// `erly-companion-beams`, loads it via
    /// `code:load_binary/3` over rpc (overwriting any
    /// stale-vsn copy already loaded), and spawns a peer-side
    /// process via `erly_companion:install_anchor/2`. Returns
    /// a handle. Fails with `PeerOtpUnsupported` if the peer's
    /// OTP major is outside the bundled `erly-companion-beams`
    /// matrix, with `CompanionLoadFailed` if the
    /// `code:load_binary` call surfaces an error, and with
    /// `CompanionVsnMismatch` if a different version is already
    /// loaded and the peer refuses to overwrite it.
    pub fn install(
        rpc: &'a mut erly_rpc::Rpc,
        adapter: &'a mut A,
        local_node: NodeName,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<Self, AnchorError<A::Error>>;

    /// Replace the cleanup actions on the live anchor.
    /// Sends `{update, NewActions}` to the anchor pid and
    /// waits for the reply.
    pub fn update(
        &mut self,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>>;

    /// Verify the peer-side anchor process is alive. RPC
    /// round-trip; returns `Ok(())` on `pong`.
    pub fn ping(
        &mut self,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>>;

    /// Run cleanup actions immediately on the peer and
    /// terminate the anchor process. The handle is
    /// consumed; the synchronous reply confirms the
    /// actions completed (or surfaces the typed error).
    ///
    /// `timeout` must be at least `min_cleanup_timeout(action_count)`,
    /// matching the companion's `reply_timeout_for/1` formula
    /// (per-action 5 s cap + 1 s dispatch margin). Anything
    /// shorter is rejected up front with
    /// `AnchorError::CleanupTimeoutTooShort`, because a
    /// caller-side timeout shorter than the companion's reply
    /// window guarantees the caller times out before the
    /// companion can report `CleanupTimeoutStillRunning`.
    pub fn cleanup_now(
        self,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>>;

    /// Terminate the peer-side anchor WITHOUT running its
    /// actions. The handle is consumed; the synchronous
    /// reply confirms the anchor has exited cleanly. Use
    /// after a destructive operation succeeds so the
    /// revert anchor does not fire. For symmetric verbs
    /// (revert == completion), cleanup_now already suffices.
    pub fn dismiss(
        self,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>>;

    /// Peer-side anchor pid. Introspection only; the
    /// caller does not message it directly.
    pub fn anchor_pid(&self) -> &Pid;
}

impl<A: erly_erldist::Adapter> Drop for Anchor<'_, A> {
    /// Best-effort fire-and-forget. The peer-side process
    /// will detect `{nodedown, _}` when the connection
    /// actually closes; an explicit `cleanup_now()` before
    /// drop is the preferred path because it surfaces
    /// errors. Drop swallows errors per the foundation
    /// rule.
}

/// Minimum sensible cleanup timeout for an anchor with
/// `action_count` registered actions. Re-exported from
/// `anchor.rs` alongside `Anchor`. Use to size
/// `cleanup_now` correctly without bringing a hard-coded
/// constant into the call site.
pub fn min_cleanup_timeout(action_count: usize) -> Duration;

/// Compile-time minimum companion library version this build
/// enforces. `Anchor::install` probes `erly_companion:version/0`
/// and rejects peers whose companion version is below this floor.
pub const MIN_COMPANION_VERSION: u32;
```

### Low-level argument builders

Re-exported at the crate root for callers that stash only the
`anchor_pid` rather than holding the full `Anchor` handle (e.g.
`erly-cover-blocking`, which may hand off the pid across a
boundary and later need to send the cleanup or update RPC args):

```text
/// Encode the `args` term for `erly_companion:cleanup_anchor/2`.
/// Returns `Err(ActionCountOverflow)` if `action_count` does not
/// fit in `i32` (the wire width the companion expects).
pub fn args_cleanup_anchor(
    anchor_pid: &Pid,
    action_count: usize,
) -> Result<Term, ActionCountOverflow>;

/// Encode the `args` term for `erly_companion:update_anchor/2`.
pub fn args_update_anchor(
    anchor_pid: &Pid,
    actions: Vec<CleanupAction>,
) -> Term;
```

### Error type

```text
pub enum AnchorError<E> {
    /// Companion library is missing, mismatched, or
    /// returned its own error.
    Companion(CompanionError),
    /// `erly-rpc` did not complete cleanly (badrpc,
    /// node-not-connected). Caller-side deadline expiry
    /// surfaces as `Timeout`, not here.
    Rpc(erly_rpc::Status),
    /// The caller-side deadline elapsed before the companion replied.
    /// Distinct from `Rpc`: the RPC was issued but the local timeout
    /// fired before a reply arrived.
    Timeout { call: &'static str },
    /// Adapter-level transport failure surfaced verbatim.
    Adapter(E),
    /// Argument-encoding failure when building the
    /// install / update / ping / cleanup RPC.
    SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated),
    /// Reply term did not match any expected shape.
    UnexpectedReply {
        context: &'static str,
        term: erly_etf::TermDescription,
    },
    /// The companion accepted `install_anchor` and spawned
    /// the peer-side process, but the reply path failed
    /// before the Rust side observed `{ok, AnchorPid}`. The
    /// peer-side anchor is alive (or has already run its
    /// cleanup on disconnect) and is untracked from the
    /// Rust side. See *Install failure semantics*.
    OrphanedInstall {
        last_known_state: OrphanState,
    },
    /// The remote `rex` process returned `{badrpc, Reason}`.
    /// Detected before any success-shape matching so that a
    /// `{badrpc, _}` envelope surfaces as `BadRpc` rather
    /// than being fabricated into a success or swallowed as
    /// `UnexpectedReply`.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// The registered action count overflows `i32`, which is
    /// the wire width the companion expects for the second
    /// arg of `cleanup_anchor/2`.
    ActionCountOverflow(ActionCountOverflow),
    /// `cleanup_now` was called with a timeout shorter than
    /// the companion's reply window for the registered action
    /// count. Use `min_cleanup_timeout(action_count)` to
    /// compute the minimum sensible timeout.
    CleanupTimeoutTooShort {
        action_count: usize,
        provided: std::time::Duration,
        minimum: std::time::Duration,
    },
}

pub enum OrphanState {
    /// We observed the underlying connection drop before
    /// timing out the reply receive. The peer-side anchor's
    /// `{nodedown, _}` has fired (or is about to); the
    /// registered actions have run (or are running).
    DisconnectFired,
    /// We timed out waiting for the reply with no signal
    /// from the connection. The peer-side anchor may still
    /// be alive and monitoring `LocalNode`; it will run
    /// cleanup whenever the connection eventually drops.
    Unknown,
}

pub enum CompanionError {
    /// The peer's OTP major version falls outside the bundled
    /// `erly-companion-beams` matrix. Operator action: bump
    /// the erly-companion-beams matrix to include this OTP
    /// version (mechanical xtask call), or downgrade / upgrade
    /// the peer.
    PeerOtpUnsupported { saw: u32, range: (u32, u32) },
    /// `code:load_binary(erly_companion, _, <bytes>)` over rpc
    /// returned an error. Carries the peer's error term.
    CompanionLoadFailed { reason: erly_etf::Term },
    /// The peer already had a `erly_companion` loaded with a
    /// different `vsn` than this build of erly ships, and the
    /// peer refused to overwrite it. Operator action: manually
    /// `code:purge(erly_companion)` on the peer, or update
    /// the peer to a newer erly build.
    CompanionVsnMismatch { peer_vsn: u32, our_vsn: u32 },
    /// The peer attempted to load the companion module but the
    /// module is not present afterwards -- either the load
    /// failed silently or a concurrent code-purge raced it.
    /// Distinct from `CompanionVsnMismatch`, which fires only
    /// when the peer reports a concrete version that differs
    /// from ours.
    CompanionNotLoaded { our_vsn: u32 },
    /// A `CleanupAction` shape passed the Rust-side type
    /// check but failed the companion's validation
    /// (e.g. a malformed `Apply` body).
    InvalidAction {
        reason: &'static str,
        /// The action term the companion sent back; preserved
        /// for multi-action call diagnostics.
        offending_action: Box<Term>,
    },
    /// Companion returned `{error, Reason}` with a
    /// reason term we forward verbatim.
    PeerError { reason: Term },
    /// The peer's cleanup reply timeout fired before the
    /// anchor process sent its reply. The cleanup may still
    /// be running on the peer; retry after a delay rather
    /// than treating this as a permanent failure.
    CleanupTimeoutStillRunning { elapsed: std::time::Duration },
    /// The peer's cleanup reply arrived and reported that one
    /// or more actions failed. All actions were attempted
    /// (no short-circuit); each failure is an `ActionFailure`.
    CleanupFailed { failures: Vec<ActionFailure> },
}

pub struct ActionFailure {
    /// The action term the companion tried to execute.
    pub action: Term,
    /// The reason the action failed (per-action error from the peer).
    pub reason: Term,
}
```

`TermDescription` is the canonical type from `erly-etf`
(`pub use erly_etf::TermDescription;` in this crate's
`error.rs`).

### Wire-shape protocol

The Rust side calls into `erly_companion` via `erly-rpc`.
Five RPCs plus a version probe make up the contract; the
wire shapes are this crate's own protocol (no OTP source
line citations apply -- they are the companion library's
exported functions).

- `erly_companion:install_anchor(LocalNodeName, [Action])`
  -> `{ok, AnchorPid} | {error, Reason}`. `Action` is one
  of: `{cover_uncover, Module, OriginalBeam}`,
  `set_coverage_mode_none`, `stop_tracer`,
  `{unregister_name, Name}`, `{delete_ets, Table}`,
  `{apply, M, F, ArgsList}`. The companion spawns a
  process, has it call `monitor_node(LocalNodeName, true)`,
  and returns the pid.
- `erly_companion:update_anchor(AnchorPid, [Action])`
  -> `ok | {error, Reason}`. Sends `{update, NewActions,
  From}` to `AnchorPid`; `AnchorPid` replies with
  `{anchor_reply, ok}` once the state is swapped. The RPC
  worker forwards that reply to the caller.
- `erly_companion:ping_anchor(AnchorPid)` -> `pong |
  {error, Reason}`. Liveness probe.
- `erly_companion:cleanup_anchor(AnchorPid, ActionCount)` ->
  `ok | {error, Reason}`. Runs the registered actions
  synchronously, using `ActionCount` to size the companion-side
  reply window, then terminates the anchor process.
- `erly_companion:dismiss_anchor(AnchorPid)` -> `ok |
  {error, Reason}`. Terminates the anchor process WITHOUT
  running its actions. The graceful-completion counterpart
  to `cleanup_anchor`.
- `erly_companion:version()` -> `Integer`. The companion
  library's version. Checked once on `Anchor::install`;
  values below the crate's compile-time minimum surface
  as `CompanionError::CompanionVsnMismatch`.

The companion-side process loop is:

```text
loop(LocalNodeName, Actions) ->
    receive
        {nodedown, LocalNodeName} ->
            run_actions(Actions);
        {update, NewActions, From} ->
            From ! {anchor_reply, ok},
            loop(LocalNodeName, NewActions);
        {cleanup, From} ->
            run_actions(Actions),
            From ! {anchor_reply, ok};
        {dismiss, From} ->
            From ! {anchor_reply, ok}
    end.
```

`run_actions/1` walks the action list and applies each in
turn. Per-action timeout and failure handling are described
in *Behavioural guarantees* below.

### Behavioural guarantees

1. **`{nodedown, _}` fires on any disconnect.** Per
   `monitor_node/2`'s contract, the anchor receives
   `{nodedown, LocalNodeName}` whether the caller exits
   cleanly, crashes, gets `kill -9`'d, or the network
   breaks. The detection latency is bounded by
   `net_ticktime` (default 60s) for the network-break case
   and is effectively immediate for process exit.
2. **Per-action 5-second timeout, skip on failure, no
   short-circuit.** The companion's `run_actions/1` wraps
   each action in a `try`-with-timeout. An action that hangs
   for more than 5 seconds is skipped and the next runs; an
   action that throws is logged on the peer side (via the
   companion's own logger; this crate does not log) and the
   next runs. The anchor does not retry. Action ordering is
   the order the caller registered them; the runner walks
   the full list regardless of how many earlier entries
   failed. Per-action error specifics worth pinning:
   `CoverUncover` is synchronous and bounded by
   `code:load_binary/3` on the original bytes (large modules
   can approach the 5-second cap); `SetCoverageModeNone`
   raises `undef` on a pre-OTP-27 peer, which the companion
   treats as "nothing to revert" and continues past, while a
   `badarg` from a runtime without coverage support is a real
   failure and surfaces; `dbg:stop/0` is a no-op when dbg is
   not running and never raises; `erlang:unregister/1` raises
   `badarg` if the name is not registered, which the runner
   catches and continues past; `ets:delete/1` raises
   `badarg` if the table does not exist, same handling;
   `Apply` inherits whatever the called MFA does. Rationale:
   one bad action should not block the others, and "name
   already gone" / "table already gone" is the success state
   for a cleanup action.
3. **`Drop` is fire-and-forget; `cleanup_now` is
   synchronous.** Callers who care about cleanup errors
   call `cleanup_now()`. `Drop` issues no RPC of its own
   -- it relies on `{nodedown, _}` to fire on the peer
   when the connection actually closes. The Rust handle
   going out of scope does not by itself drop the dist
   channel; the caller's connection lifecycle owns that.
4. **`install` is idempotent at the per-`Anchor` level,
   not per-peer.** Multiple `Anchor` handles on the same
   peer are independent processes with independent action
   lists. A caller that wants a single coalesced
   cleanup set should `update()` rather than installing a
   second anchor.
5. **Companion version is checked first; load only if absent.**
   `Anchor::install` probes `erly_companion:version/0` BEFORE
   loading any `.beam`. Three outcomes:
   - The probe returns an integer >= `MIN_COMPANION_VERSION`:
     the companion is already loaded at an acceptable version
     and the load is skipped entirely.
   - The probe returns an integer below `MIN_COMPANION_VERSION`:
     `install` returns `CompanionError::CompanionVsnMismatch`
     WITHOUT loading -- a wrong-version peer's existing
     companion stays untouched.
   - The probe surfaces `{badrpc, {'EXIT', {undef, _}}}` (the
     companion is not loaded): `install` loads the bundled
     `.beam` for the peer's OTP major via `code:load_binary/3`,
     then re-probes `version/0`. A re-probe below
     `MIN_COMPANION_VERSION` still surfaces
     `CompanionVsnMismatch` (now the binary IS loaded). A
     re-probe that still returns the `undef` shape surfaces
     `CompanionNotLoaded` instead -- the load reply reported
     success but the module is not on the peer's code path
     (silent rejection or a concurrent code-purge race), so we
     do not fabricate a `peer_vsn`.
   Subsequent `update` / `ping` / `cleanup_now` calls trust
   the install-time check.
6. **`cleanup_now` and `dismiss` both consume the anchor;
   `nodedown` after either is a no-op.** `cleanup_now`
   sends `{cleanup, From}` to the anchor pid; the anchor
   runs `run_actions/1` synchronously, replies
   `{anchor_reply, ok}`, and exits. `dismiss` sends
   `{dismiss, From}`; the anchor replies `{anchor_reply,
   ok}` and exits WITHOUT running actions. In both cases
   the anchor process is gone, so any subsequent
   `{nodedown, _}` that would have been delivered to it is
   dropped by the OTP mailbox -- the actions do not run
   twice (after `cleanup_now`) and do not run at all
   (after `dismiss`). Callers who want "only on
   unexpected disconnect" semantics call `dismiss` on the
   success path; callers who want the actions to run on
   both paths use `cleanup_now` or simply drop the handle.

## Install failure semantics

`Anchor::install` does up to five observable steps in this order:
OTP-release probe (`erlang:system_info(otp_release)`), companion
version probe (`erly_companion:version/0`), conditional `.beam`
load (`code:load_binary/3` with the matrix-selected blob -- skipped
when the first version probe already shows an acceptable version),
conditional re-probe of `version/0` after a load, `install_anchor`
RPC dispatch, receipt of the `{ok, AnchorPid}` reply. The
recovery posture depends on where the failure lands.

### Pre-install failures

Failures before the `install_anchor` RPC reaches the companion
leave no peer-side anchor state. Clean errors, no orphan.

- **OTP-release probe returned an unexpected shape.** A
  charlist that does not parse as `u32` surfaces as
  `AnchorError::UnexpectedReply` carrying the original term.
- **OTP major outside the bundled matrix.** Surfaces as
  `CompanionError::PeerOtpUnsupported { saw, range }`.
- **`code:load_binary/3` returned `{error, Reason}`.** Surfaces
  as `CompanionError::CompanionLoadFailed { reason }`.
- **Companion version below the minimum.** Surfaces as
  `CompanionError::CompanionVsnMismatch { peer_vsn, our_vsn }`.
  No `install_anchor` RPC was issued.
- **Companion module not present after the post-load re-probe.**
  Surfaces as `CompanionError::CompanionNotLoaded { our_vsn }`.
  `code:load_binary/3` reported `{module, erly_companion}` but
  the follow-up `version/0` probe still returned the `undef`
  shape; either the load was silently rejected or a concurrent
  code-purge raced it. No `install_anchor` RPC was issued.
- **`install_anchor` RPC fails before the companion's
  function body runs.** Encode error, peer rejected the call
  (e.g. `badrpc`), adapter transport error before the
  request landed. Returns `Err(AnchorError::Rpc(_))`,
  `AnchorError::Encode(_)`, or `AnchorError::Adapter(_)`.
  The peer never spawned the anchor process; nothing to
  clean up.

### Mid-install failures

Failures *after* the companion has spawned the peer-side
anchor process but *before* the Rust side has the
`AnchorPid` are the interesting case. The companion's
`install_anchor/2` runs `spawn` then sends back
`{ok, AnchorPid}`; if the reply path fails (adapter
`Closed` mid-receive, reply timeout, malformed envelope),
the Rust side returns
`Err(AnchorError::OrphanedInstall { last_known_state })`.

The peer-side anchor process is *not* leaked. It called
`monitor_node(LocalNodeName, true)` as the first thing its
loop did; when the underlying dist connection eventually
drops (now, soon, or whenever the caller's lifecycle
finishes), `{nodedown, LocalNodeName}` lands in its
mailbox and `run_actions/1` executes per the *Behavioural
guarantees* contract. The peer-side process is the
authoritative cleanup mechanism; the Rust-side `Anchor`
handle is the user-facing API for `update` / `ping` /
`cleanup_now`. They can decouple under failure; the
cleanup still runs.

`OrphanState::DisconnectFired` is returned when the Rust
side observed the adapter close before the receive timed
out -- the anchor's `{nodedown, _}` has fired (or is
firing). `OrphanState::Unknown` is returned when the
receive timed out with no signal from the connection --
the anchor is most likely still alive on the peer and
will run cleanup whenever the connection eventually
drops. The deadline is only declared after a final
non-blocking drain of the adapter, so a reply the peer
already sent that was still sitting in the inbound
buffer wins over a coincident deadline rather than
becoming a false `OrphanedInstall`; the same discipline
`erly-rpc-blocking`'s drive loop applies, and the same
one OTP's `gen:call` gets for free by selecting the
reply arm in the `receive` that observes the timeout.

### Recovery strategies

- **Retry.** Reconnect to the same peer with the same
  `local_node` identity, then call `Anchor::install`
  again. The orphan from the previous attempt is
  independent: it has its own pid, its own
  `monitor_node` registration, its own action list. The
  new anchor is a separate process, separately tracked.
  Two anchors monitoring the same `LocalNode` will both
  fire their actions on disconnect; this is by design
  per *Behavioural guarantees* point 4. Callers who
  must avoid duplicate-action effects should make their
  actions idempotent (deleting an already-deleted ETS
  table is a no-op the runner catches; same for
  `unregister_name`. `CoverUncover` and
  `SetCoverageModeNone` are naturally idempotent --
  reloading the original bytes twice and erasing an
  already-absent `persistent_term` key both succeed).
- **Trust the orphan.** For one-shot Rust processes
  whose only intent is "make sure peer-side state
  evaporates if I die," the orphan does the job. The
  caller can treat `OrphanedInstall` as a soft
  success: the cleanup contract is in force on the peer
  side even though the Rust handle never materialised.
- **Discover-and-adopt.** A future
  `Anchor::list_existing(rpc, adapter, local_node) ->
  Result<Vec<Anchor>, _>` could query the companion for
  anchors registered against `local_node` and return
  reattached handles. Deferred from v0.1 -- see
  *Out of scope*.

## Recipe: re-installing anchors on reconnect

Anchors are scoped to the dist connection they were installed on.
When the underlying connection drops, the peer-side anchor process
fires its cleanup actions and exits; the next connection to the
same peer is a fresh dist context with no anchor state. Service
callers maintaining peer-side cleanup coverage across pool
reconnections (see `docs/crates/erly-dist-pool-blocking.md`) compose the
two crates with this loop:

```text
Service callers maintaining anchors across pool reconnections:

1. Track per-peer Anchor handles in your service state.
2. Subscribe to PoolEvent stream (or call Pool::poll_events).
3. On PeerDown for peer X: the anchor for X is implicitly dead
   (peer-side process fired cleanup on disconnect). Drop the
   handle from your service state.
4. On PeerUp (whether initial connect or reconnect) for peer X:
   if your service needs anchors for X, call Anchor::install
   against X's new connection and store the new handle.

Anchors don't auto-resurrect across reconnects; cleanup-on-disconnect
is the safety mechanism, not session resumption.
```

The pool's `PeerUp` event fires on every successful `Up`
transition -- the initial connect and every reconnect; the
recipe is uniform across both. Callers that need to distinguish
"first install" from "re-install" track that themselves (the
`Anchor` handle alone does not carry the distinction).

## Recipe: anchor-guarded destructive verbs

Anchors compose naturally with operations that must be reverted
if the caller dies unexpectedly. Two patterns:

**Symmetric verb** (revert == completion, e.g. `sys:suspend` ->
`resume`): the cleanup action is the same as the completion
action. Use `cleanup_now` on the success path -- it runs
`resume` -- and the anchor fires the same `resume` if the
caller dies.

```text
actions = [Apply { sys, resume, [Pid] }]
anchor = Anchor::install(rpc, adapter, local_node, actions, timeout)?;
sys::suspend(Pid)?;  // or equivalent RPC
// ... work ...
// Success: cleanup_now runs resume (same as completion).
anchor.cleanup_now(timeout)?;
// Caller-death: anchor fires resume on {nodedown, _}.
```

**Asymmetric verb** (success != revert, e.g.
`supervisor:start_child`): the success path should NOT run the
revert. Use `dismiss` on the success path -- it exits the anchor
without running actions -- and the anchor fires the revert only
if the caller dies.

```text
actions = [
    Apply { supervisor, terminate_child, [Sup, ChildId] },
    Apply { supervisor, delete_child,    [Sup, ChildId] },
]
anchor = Anchor::install(rpc, adapter, local_node, actions, timeout)?;
supervisor::start_child(Sup, ChildSpec)?;  // or equivalent RPC
// ... work ...
// Success: dismiss exits the anchor; the child is kept.
anchor.dismiss(timeout)?;
// Caller-death: anchor runs terminate_child + delete_child on
// {nodedown, _}, reverting the start.
```

Both patterns use `CleanupAction::Apply { module, function, args
}` -- no new typed variants are needed. The action list is
shape-validated on install; the semantics of what the MFA does
are the caller's responsibility per the scope contract.

## Companion library contract

The peer-side library is `erly_companion`, in the
`crates/erly-companion-beams/companion/` directory of this
repository. Its shipped scope doc is
`docs/crates/erly-companion-beams.md` (the Rust crate that
bundles the compiled `.beam` blobs). The library:

- Is loaded onto the peer by this crate on every
  `Anchor::install` call. The compiled `.beam` payloads
  ship in the sibling `erly-companion-beams` crate as
  `include_bytes!()` constants -- one per supported
  peer-OTP major. The install path queries
  `erlang:system_info(otp_release)`, selects the matching
  blob, and loads it via `code:load_binary/3` over rpc.
  The peer needs no rebar3 dep, no mix dep, no
  pre-deployed Erlang library; anchor brings its own
  companion.
- Exports the six functions named in *Wire-shape
  protocol*. Their signatures are part of the contract
  this scope doc declares; matching the companion's
  exported names and arities is a stability obligation
  for the v0.1 release.
- Reports its version as an integer (monotonically
  increasing). This crate's compile-time `MIN_COMPANION_VERSION`
  is the floor; the companion library may evolve above
  it, but never below without coordinated bump.
- Implements the action-runner with the per-action
  5-second timeout and skip-on-failure semantics from
  *Behavioural guarantees*.

The Rust side checks the companion is present and
versioned correctly on `Anchor::install`; absence or
mismatch surfaces as a typed `CompanionError`. The
companion's source, build, and deployment story are the
companion library's scope doc's problem, not this crate's.

## Out of scope

### Out of domain

Permanent, principled scope cuts.

- **Arbitrary code execution on the peer.** The
  `CleanupAction` enum is closed -- five typed variants
  cover the recurring shapes plus a typed `Apply` MFA for
  the long tail. Shipping Erlang source or bytecode for
  the peer to execute on disconnect is fabrication
  territory and HCR-safety adjacent. This crate does not
  do it; callers needing more flexibility extend the
  enum upstream (the companion's `run_actions/1` is the
  closed interpreter).
- **Async runtimes.** ADR 0002. This crate is the blocking
  surface; the async sibling `erly-anchor-tokio` ships the
  same API shape over a tokio adapter as a separate crate.
- **Salsa.** ADR 0003. This crate is operational, not a
  query layer.
- **Logging.** Foundation rule. Errors are typed values
  surfaced through `AnchorError`.
- **Reconnection after the connection drops.** Once the
  dist channel is gone, the `Anchor` is moot -- the
  peer-side process has either already run cleanup or
  is about to. Reconnecting is the connection-pool's
  job (out of this crate's domain).
- **Discovery of the peer.** Cluster-strategy concern,
  not this crate's. The caller brings a `NodeName`
  for the peer; how they found it is out of scope.
- **System-level cleanup actions.** `code:purge/1`,
  `application:stop/1`, `init:stop/0`, `file:close/_`,
  socket / port close, supervisor-tree teardown. These are
  application-lifecycle operations, not caller-scoped
  cleanup. A tool that walks in and disconnects should not
  be in the business of stopping the peer's applications or
  unloading its code; the trust boundary belongs to the
  operator who deployed the peer. `code:purge/1` is also
  HCR-safety adjacent (purging code with live processes
  kills those processes) and belongs with safety-aware
  callers, not in this crate. Callers who genuinely
  need a system-level operation surface use
  `CleanupAction::Apply` with explicit eyes-open intent.

### Deferred (with engineering reason)

- **Streaming / closure-style cleanup actions.** "Run
  this arbitrary Erlang function on disconnect," shipped
  as serialised bytecode or as a fun reference, is the
  natural follow-on. *Engineering reason:* serialising
  funs across the dist channel is fabrication territory
  and HCR-safety adjacent (the loaded code may not match
  on the peer side; the binding closure may reference
  modules absent on the peer). The right home for this
  is alongside HCR-safety primitives when a safe-fun
  protocol exists. Until then, `CleanupAction::Apply
  { module, function, args }` covers the cases callers
  can name in advance.
- **Discover-and-adopt for orphan anchors.** A future
  `Anchor::list_existing(rpc, adapter, local_node) ->
  Result<Vec<Anchor>, _>` would query the companion for
  anchors already registered against `local_node` and
  return reattached `Anchor` handles -- the recovery
  path for the `OrphanedInstall` case described in
  *Install failure semantics*. *Engineering reason:* the
  discovery RPC needs a new companion-side export
  (`erly_companion:list_anchors/1`) and a story for
  re-establishing the per-anchor wire contract from the
  peer side (the Rust handle holds borrows; reattachment
  has to re-acquire them). The orphan-as-safety-net
  posture already covers the cleanup contract without
  the rehandle surface, so the functional gap is narrow:
  the ability to call `update` or `cleanup_now` on an
  orphaned anchor. The companion-side export and
  reattachment protocol are the preconditions; both are
  unbuilt.
- **Batched install / update.** Installing N anchors on the
  same peer today costs N RPC round trips; a batched
  `install_many(Vec<Vec<CleanupAction>>) -> Vec<Anchor>`
  would amortise. *Engineering reason:* the batched shape
  needs a partial-success protocol on the companion side
  (what happens when anchor 3 of 5 fails to spawn?) and a
  matching error-collation surface in Rust. The companion
  does not export a batched install entry point today;
  adding one is a protocol-version bump on the peer side.
  The existing per-anchor `install` stays the canonical
  path; the batch is additive convenience, not a
  functional gap.

## Definition of done for v0.1

- Re-exports: `Term` (from `erly-etf`); `Rpc`, `SpawnNotNegotiated`,
  `Status` (from `erly-rpc`); `Atom`, `NodeName`, `Pid` (from
  `erly-symbols`).
- The full public surface (`Anchor` + five methods,
  `CleanupAction` enum, `AnchorError` + `CompanionError`
  enums) implemented as documented. No `unsafe`, no
  `panic!` on user input; `expect` on static atoms and
  validated inputs (infallible by construction) is acceptable
  per resilience.md.
- `Anchor::dismiss` implemented: sends
  `erly_companion:dismiss_anchor(AnchorPid)` and returns
  `Ok(())` on success; exits the peer-side anchor WITHOUT
  running its registered actions.
- The six wire-shape RPCs (including `dismiss_anchor`)
  encode and decode against the declared protocol. The
  version probe runs on every `install`.
- Per-action 5-second timeout and skip-on-failure
  behaviour in the companion library, mirrored in the
  Rust-side test that exercises a slow action.
- Mock-adapter unit / lifecycle tests
  (`tests/lifecycle.rs`, `tests/reply_unwrapping.rs`)
  via `erly_otp_harness::mock::MockAdapter`: one test
  per error variant, install/update/ping/cleanup_now/dismiss
  envelope assertions, drop-without-cleanup_now does
  not RPC.
- Real-OTP integration test (`tests/realotp.rs`) via
  `erly_otp_harness::OtpFixture`: loads the
  `erly_companion` library onto the ephemeral node,
  installs an anchor with a `DeleteEtsTable` action,
  drops the caller's dist connection, reconnects, and
  asserts the ETS table is gone. Second scenario:
  explicit `cleanup_now` runs synchronously and the
  reply confirms. Third scenario: `dismiss` exits the
  anchor without running the action; the ETS table still
  exists afterward.
- `pub use erly_etf::TermDescription;` in `error.rs`;
  no local `TermDescription` redefinition (canonical
  type lives in `erly-etf`).
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`
  with edges to `erly-symbols` (1), `erly-erldist` (4),
  `erly-erldist-blocking` (5), `erly-rpc` (4). All
  five gates green: `cargo build --workspace`,
  `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace`, `cargo fmt
  --check --all`, `cargo xtask check-layers`.
- Per-`AnchorError` variant unit test asserting the
  specific typed error fires for the constructed
  scenario.
- Install partial-failure tests:
  - Pre-install: scripted `MockAdapter` replies to the
    version probe with an integer below
    `MIN_COMPANION_VERSION`; assert no `install_anchor` RPC
    was sent and the error is
    `CompanionError::CompanionVsnMismatch`.
  - Mid-install: scripted `MockAdapter` accepts the
    `install_anchor` request, then drops the reply (close
    or hang); assert `Err(AnchorError::OrphanedInstall
    { last_known_state: DisconnectFired | Unknown, .. })`
    fires with the right state. Under `OtpFixture` the
    same scenario asserts the peer-side anchor (whose pid
    is extractable from the trace) ran its cleanup
    actions when the connection actually closed.
- Scope-doc Status set to `ready (v0.1)` and the
  per-crate at-a-glance row in `02-roadmap.md` updated
  accordingly.

## Test strategy

- **Unit tests against constructed reply terms.** One
  test per `AnchorError` and `CompanionError` variant.
  `CompanionLoadFailed` is exercised by feeding the
  decoder a `{error, Reason}` reply to the
  `code:load_binary` RPC; `CompanionVsnMismatch` by
  feeding an integer below the minimum to the version
  probe; `InvalidAction` by feeding the companion's
  documented `{error, {bad_action, _}}` reply to
  `install_anchor`.
- **Mock-adapter lifecycle tests.** `MockAdapter`
  records sent envelopes and replies with canned terms.
  Coverage: install -> ping -> update -> cleanup_now
  happy path; install -> dismiss happy path; install
  with version-mismatch reply; drop-without-cleanup_now
  issues no RPC; cleanup_now and dismiss each consume the
  handle (compile-time enforced by `self`).
- **Real-OTP integration test.** `OtpFixture` boots an
  ephemeral node with the `erly_companion` library on
  its code path. Scenario 1: installs an anchor that
  will `DeleteEtsTable(some_table)`; drops the
  connection; asserts the table is gone. Scenario 2:
  explicit `cleanup_now` runs synchronously; asserts the
  reply confirms and the table is gone. Scenario 3:
  `dismiss` exits the anchor without running actions;
  asserts the table STILL EXISTS afterward.
- **No separate oracle file.** Per ADR 0016 (adapter-
  crate oracle carve-out), this crate's wire shapes are
  the companion library's protocol, not an OTP-defined
  format. The real-OTP integration test is the live
  differential. The companion library's own tests
  (separate artifact) pin its end of the contract.

## Trust model

The peer is cookie-authenticated at the dist layer; same
posture as the rest of the live-node adapter family. The
caller trusts the deployed `erly_companion` library
is what it claims to be -- the operator deployed it, the
same operator deployed the rest of the peer's code, and
the trust boundary is the BEAM node's code path. A
malicious companion implementation could ignore actions
or run different ones; that is the same threat model as
a malicious peer-side `application:start/1` handler,
out of scope per the project's trust model. Same-access
caveat applies: the user attacking themselves is out of
scope.

## Performance budget

- **Cold path.** `install` is one round-trip plus the
  version probe (two RPCs). Latency dominated by the
  dist round-trip (sub-millisecond on loopback, tens of
  milliseconds on a typical LAN). Crate-local work --
  encode + decode + handle construction -- is
  microseconds.
- **Warm path.** `update`, `ping`, `cleanup_now` are each
  one round-trip. Per-call crate-local overhead in the
  microseconds. No long-running steady state -- the
  anchor's job is to wait for `{nodedown, _}`, which has
  no Rust-side cost.
- **"Don't be embarrassing".** The crate adds no work
  beyond what the underlying RPC demands.
  The OTP-release probe accumulates the peer's ASCII decimal
  charlist directly into `u32` without allocating a temporary
  string.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a workload that installs and tears down
  hundreds of anchors per second (a fan-out tool
  spraying anchors across a cluster) where the
  installation overhead becomes visible.

## Runtime stance

Blocking adapter, `!Send` (the underlying `DistConnection`
is `!Send`); `!Sync` (one caller per anchor handle).
Matches the rest of the live-node adapter family.
`std`-only plus `erly-symbols`, `erly-etf` (for `Term`
and `TermDescription`), `erly-erldist`,
`erly-erldist-blocking`, `erly-rpc`, `erly-rpc-blocking`,
`erly-companion-beams` (bundled `.beam` matrix), and
`thiserror`.

## Open questions

1. **Library mode vs spawned mode.** v0.1 requires the
   `erly_companion` library on the peer's code path.
   An alternate "spawn the anchor process from a small
   built-in function via `erlang:spawn/3` with no
   peer-side code" mode would lift the deployment
   requirement, but at the cost of a limited
   `CleanupAction` set (only what can be expressed
   without helper modules). Not earned at v0.1; the
   bundled-companion path covers the normal case. The
   mode earns its place when targeting locked-down
   production nodes whose operators cannot or will not
   accept a `code:load_binary` of a foreign module
   (e.g. a forensic tool reaching into a node it does
   not own).
2. **Multiple-anchor coordination on the same peer.**
   v0.1 supports it trivially -- each `Anchor` is its
   own peer-side process with its own action list. A
   future "coalesced anchor" abstraction that merges
   multiple callers' actions into a single peer-side
   process would reduce the peer-side process count for
   fan-out tools. Not earned at v0.1; per-`Anchor`
   isolation is the right default.
3. **Per-action timeout configurability.** v0.1 hard-
   codes 5 seconds per action in the companion's
   `run_actions/1`. A configurable per-action timeout
   (sent as part of the action tuple) would let
   callers tune for known-slow cleanup (e.g. a
   `CoverUncover` per module over a big module set). The
   5-second cap is adequate for the typed variants
   today; a workload where it is too short (large
   module sets, slow peers) would justify adding the
   parameter. The semantics of "skip on timeout"
   should be re-examined at the same time -- a long
   action may still complete; a configurable
   "best-effort vs strict" mode may earn its place.
4. **Conditional cleanup ("only on unexpected disconnect").
   Resolved.** `Anchor::dismiss` shipped (protocol vsn 4).
   `dismiss` exits the peer-side anchor process WITHOUT
   running its actions -- the graceful-completion
   counterpart to `cleanup_now`. The safe-destructive-verb
   workflow motivated it: `supervisor:start_child`
   registers a revert anchor (`terminate_child` +
   `delete_child`); on success the caller calls
   `dismiss` (keep the child); on caller-death the anchor
   runs the revert. See *Recipe: anchor-guarded destructive
   verbs*.
5. **Anchor hierarchy / coalesced anchors.** A caller
   building compound peer-side state (cover instrumentation
   plus a tracer plus an ETS table for the same logical
   workflow) installs three anchors today. A
   parent-child shape -- one parent anchor whose cleanup
   triggers child cleanup, or a single anchor carrying a
   tagged action set the caller adds to incrementally --
   would let the caller model the compound state as one
   unit. *Engineering reason for deferral:* the right
   shape (parent-child vs tagged-set vs neither) depends
   on a real workflow profile; designing the abstraction
   ahead of the workflow is the kind of speculative work
   the stewardship doc warns against. Until then,
   Open question 2's coalesced-anchor sketch covers the
   same ground.

## Notes on design choices

Six load-bearing decisions, surfaced because the
alternatives are tempting:

- **`monitor_node`-based detection, not link-to-
  controller.** The natural temptation is to find the
  dist controller pid on the peer side and link the
  anchor to it: when the controller exits, the anchor's
  trap-exit handler runs cleanup. We deliberately do
  not. The dist controller is an `erts_internal`-
  flavoured implementation detail; its pid is not part
  of OTP's stable contract, and finding it requires
  poking at internal data structures. `monitor_node/2`
  is the documented public BIF for "tell me when the
  connection to that node goes away," and OTP's own
  `net_kernel` relies on the same mechanism for its
  `nodedown` notification. Using the public BIF avoids
  the version-skew risk and the
  `erts_internal`-coupling.
- **Typed `CleanupAction` enum, not free-form MFA.**
  A single `Apply { M, F, A }` variant would cover
  every use case the typed variants do; we picked the
  named variants plus `Apply` for the long tail. The
  typed variants document intent (a reviewer reading
  the call site sees "revert this module's coverage
  instrumentation on disconnect" without parsing an
  MFA), constrain the
  companion's validation surface (we check shape on
  each variant rather than trusting a generic MFA), and
  give the companion's `run_actions/1` a closed set to
  optimise -- e.g. `StopTracer` runs both `dbg:stop/0`
  and the trace BIF cleanup in one shot. `Apply` is the
  escape valve for the cases we did not enumerate.
- **Single crate, no codec / -live split.** Per ADR
  0017, the split-crate pattern applies to
  BIF-query wrappers where the codec is the value-add.
  This crate's value-add is the lifecycle contract --
  the peer-side process, the `{nodedown, _}`
  subscription, the action runner. Splitting into a
  `erly-anchor` codec + `erly-anchor-live` adapter
  would be ceremony, not separation of concerns: the
  codec would have nothing to do (the wire shapes are
  the companion's protocol, which the live half drives
  end-to-end). The single-crate lifecycle pattern
  matches `erly-trace-blocking` and `erly-msacc-blocking`.
- **Orphan anchor is a safety feature, not a bug.** When
  `install`'s reply path fails after the companion has
  spawned the peer-side process, the natural temptation
  is to treat the resulting orphan as a leak and design a
  best-effort kill RPC ("if we can't get the pid, ask the
  companion to terminate any anchor registered against
  this `LocalNode`"). We deliberately do not. The peer-
  side process is the *authoritative* cleanup mechanism;
  its `monitor_node` subscription is exactly the contract
  the caller asked for at `install` time, and it
  honours that contract regardless of whether the
  Rust-side handle exists. Killing the orphan would
  *remove* the cleanup safety net during the very window
  the caller needs it most -- the failure path. The
  Rust-side handle is the user-facing API for `update`
  / `ping` / `cleanup_now`; its absence after a partial-
  failure install means those interactive operations are
  unavailable, but the cleanup-on-disconnect promise is
  unaffected. `OrphanedInstall` surfaces the situation to
  the caller as a typed error so they can choose retry,
  trust-the-orphan, or (eventually) discover-and-adopt;
  the choice is the caller's, not this crate's.
- **Anchors are not session-resumable across reconnect.**
  The natural temptation is to have anchors auto-resurrect
  when the pool reconnects -- the caller would not have to
  re-install on every `PeerUp`, and the cleanup contract
  would feel "always on" from the caller's perspective. We
  deliberately do not. Re-install matches OTP-faithful
  semantics: a new dist connection is a new context, and the
  previous connection's `monitor_node` subscription is gone
  with the peer-side process that owned it. Auto-resurrection
  would require the pool to know which anchors were
  registered against which peer, which contradicts the
  caller-side anchor-management discipline (the pool
  surfaces lifecycle, the caller composes; see
  `docs/crates/erly-dist-pool-blocking.md`'s *Anchor management*
  out-of-domain entry). The cleanup-on-disconnect promise
  is the safety mechanism that bounds peer-side state to the
  connection's lifetime; session resumption is a different
  contract the crate does not offer. Re-install on `PeerUp`
  is cheap (one round-trip plus the version probe; see
  *Performance budget*) and the recipe is uniform across
  initial connect and reconnect (see *Recipe: re-installing
  anchors on reconnect*).
- **Companion bundled and loaded in-band; no operator
  deployment required.** The crate ships compiled
  `erly_companion.beam` payloads (one per supported
  peer-OTP major, via the sibling `erly-companion-beams`
  crate) and loads the matching blob on every
  `Anchor::install` via `code:load_binary/3` over rpc,
  selecting by `erlang:system_info(otp_release)`. The
  alternative -- requiring the operator to deploy a
  rebar3 or mix companion dep before any tool built on
  erly-anchor can connect -- polls the wrong audience:
  erly's primary audience is tool builders, and a tool
  builder who must first convince every operator to ship
  a sidecar library has no tool to build. Version-skew
  is bounded by the per-OTP-major matrix in
  `erly-companion-beams` plus a `vsn` probe on install
  that enforces protocol-version agreement; mismatch
  surfaces as a typed `CompanionVsnMismatch`. We accept
  the trust cost of loading code on a remote node
  because the alternative deadlocks adoption.
