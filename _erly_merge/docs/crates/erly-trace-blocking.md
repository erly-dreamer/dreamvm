# erly-trace-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-trace-events`, `erly-rpc`, `erly-rpc-blocking`,
`erly-erldist`, `erly-tracer-client`,
`erly-erldist-blocking`)
Peer-OTP: 26.0+ (legacy `dbg` API; default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

A safe, recipe-driven live tracer for BEAM nodes. Wraps the
OTP `dbg` API and `erlang:trace/3` so a tool builder can say
"trace these MFA patterns on these processes for this long,
emit events to me, then stop and clean up" without having to
hand-assemble RPC calls, run a TCP listener, manage a tracer
process, and remember to `dbg:stop()` on every exit
path.

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes (start / configure /
  stop the remote tracer).
- `erly-erldist-blocking` carries those envelopes over
  distribution.
- `erly-tracer-client` reads the live trace stream from the
  IP-mode tracer port.
- `erly-trace-events` types the event stream.

Today, gluing them together is the caller's problem, and
the failure modes (forgotten cleanup leaving a node tracing
indefinitely, runaway match specs drowning the tracer,
unbounded buffer growth, broken-pipe leaks) are the reason
ad-hoc dbg use is dangerous in production. `erly-trace-blocking`
is the layer that owns the lifecycle: start, stream, bound,
stop, regardless of how the caller exits.

Tool builders reach for this crate when they need:

- A redbug-style ad-hoc tracer for live incident inspection
  ("show me everything `my_app:handler/2` returns for the next
  60 seconds or 1000 calls, whichever comes first, then stop").
- A scripted tracer for CI / soak-test harnesses that captures
  evidence without operator hand-holding.
- A building block under interactive observability tools
  (CLI explorer, web dashboards, IDE hooks) that need a
  bounded, safe live-tracing primitive.

This is the natural first crate of the live-node family: every
static-side parser its profiler siblings will use has shipped
(`erly-trace-events`, `erly-fprof`, `erly-eprof`, `erly-cprof`,
`erly-msacc`, `erly-instrument`), and live tracing has the
highest tool-builder demand of the family.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`:
  - `tracer/0,1,2,3` (line ~1010), the tracer-process model
  - `tp/2,3,4`, `tpl/2,3,4` (lines 534, 631), call-trace
    pattern setup
  - `p/1,2` (lines 1554, 1647), per-process flags
  - `stop/0` (line 1723); `stop_clear/0` (line 1756, deprecated alias)
  - `trace_port/2` (file / ip / port tracers)
  - `read_term/2` (line 2667), wire framing covered by
    `erly-trace-events`.
- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  - `trace/3` (line 6672), `trace_pattern/2,3` (lines 10286, 10327).
- `~/github/erlang/otp/lib/kernel/src/trace.erl`: the OTP 27+
  session-based BIFs (`session_create`, `process`, `function`,
  `session_destroy`); deferred for v0.1, see Out of scope.
- redbug (Mats Cronqvist): public reference for the safety
  features that motivate this crate -- message-count limits,
  time bounds, automatic cleanup. We do not depend on or
  imitate redbug's API; we adopt the same safety posture.

## Scope

A single crate exposing one connection type, one trace-session
type, a recipe builder, and a typed error.

### Crate-wide shape

```text
pub struct TraceClient<A: Adapter = DistConnection> { /* private */ }

impl TraceClient {
    /// Connect to a remote BEAM node and prepare for tracing.
    /// Owns a `DistConnection` (control plane) and is ready to
    /// open trace sessions on demand. Multiple sequential
    /// sessions per `TraceClient` are supported; concurrent
    /// sessions are not (one tracer port per TraceClient in v0.1).
    /// Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, TraceClientError>;
}

impl<A: Adapter> TraceClient<A> {
    /// Build a `TraceClient` from caller-supplied parts.
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses `connect`; useful for multi-family wrappers.
    /// Also the entry point tests use with `MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    /// Per-control-plane-RPC deadline. Defaults to the standard
    /// `erly_rpc_blocking::DEFAULT_RPC_TIMEOUT`.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    // Node-bound construction lives on the host crate per ADR 0025:
    // see `Node::start_trace_blocking` in `erly-node-blocking`. It borrows a
    // real local pid from the Node's ProcessRegistry, wires this
    // client to the Node-owned adapter, and returns
    // `(TraceClient, Pid)`. The entry point cannot live on
    // `TraceClient` itself without violating the layer rule
    // (erly-node-blocking is layer 7, this crate is layer 5).

    /// Start a trace session per the recipe. The returned
    /// `TraceSession` is an iterator of typed events.
    /// Dropping it issues the cleanup RPC and tears down
    /// the tracer port. No-op cleanup is acceptable; double
    /// cleanup is harmless.
    pub fn trace<'a>(
        &'a mut self,
        recipe: &Recipe,
    ) -> Result<TraceSession<'a>, TraceClientError>;

    /// Peer info / negotiated dist flags, mirrored from the
    /// underlying `DistConnection` for diagnostic output.
    pub fn peer(&self) -> &PeerInfo;

    /// Probe the peer's node name via `erlang:node()`. Checks that
    /// the dist connection is alive before opening a trace session.
    pub fn probe(&mut self) -> Result<Atom, TraceClientError>;

    /// Explicit close. Equivalent to letting `TraceClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking`.
    pub fn close(self);
}

pub struct TraceSession<'a, A: Adapter = DistConnection> { /* private; borrows TraceClient */ }

pub enum SessionPoll {
    Event(Box<TraceEvent>),
    Idle,
    Stopped,
}

impl<'a> TraceSession<'a> {
    /// Pull the next typed event. Each trace-stream read is
    /// bounded by the shorter of `read_timeout` and the
    /// remaining `max_duration`.
    /// Idle timeouts re-check the limits and resume the same frame.
    /// Returns `Ok(None)` on clean stop (limit reached, time
    /// up, or remote tracer closed); `Err(_)` on framing,
    /// transport, or RPC failure.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TraceClientError>;

    /// Read until an event, idle timeout, or clean stop. Retain partial
    /// frames on Idle so the caller can handle controls before retrying.
    /// This is a blocking read, bounded per read by the recipe's timeout
    /// and remaining duration. A timeout at the duration cap is Stopped.
    pub fn poll_event(&mut self) -> Result<SessionPoll, TraceClientError>;

    /// Stop early. Issues the cleanup RPC immediately;
    /// subsequent `next_event()` returns `Ok(None)`.
    pub fn stop(self) -> Result<TraceSummary, TraceClientError>;
}

impl<'a> Iterator for TraceSession<'a> {
    type Item = Result<TraceEvent, TraceClientError>;
    fn next(&mut self) -> Option<Self::Item>;
}

impl<'a> Drop for TraceSession<'a> {
    /// Best-effort cleanup: RPC `dbg:stop()`, close the
    /// TCP tracer connection, log nothing (foundation rule).
    /// Errors during Drop are swallowed; explicit `stop()`
    /// is the way to surface them.
    fn drop(&mut self);
}
```

### Wire encoders (shared with `erly-trace-tokio` via `_recipe_internals`)

Six free functions in `recipe.rs` are exported via the `#[doc(hidden)]`
`pub mod _recipe_internals` module:

```text
pub fn encode_recipe_envelopes(recipe: &Recipe) -> Result<Vec<RpcEnvelope>, TraceClientError>;
pub fn encode_tracer_call(port_fun: Term) -> RpcEnvelope;
pub fn encode_trace_port_spec_call() -> RpcEnvelope;
pub fn encode_trace_port_control_call(node: Atom) -> RpcEnvelope;
pub fn encode_stop_call() -> RpcEnvelope;
pub fn encode_receive_match_spec_call() -> RpcEnvelope;
```

The same module also re-exports the session limit tracker:

```text
pub struct LimitTracker { /* private */ }  // new, record_event, check_duration,
                                           // effective_read_timeout
pub enum LimitDecision { Continue, StopMaxEvents, StopMaxDuration }
```

`erly-trace-tokio` uses these to enforce the same `max_events` /
`max_duration` budget its public `Recipe`/`Limits` surface promises,
without duplicating the decision logic.

These are implementation-sharing utilities: `erly-trace-tokio` imports
them via `erly_trace_blocking::_recipe_internals as recipe` so the two
clients stay in sync without duplicating encoding logic. They are not
part of the documented external API (`_recipe_internals` is
`#[doc(hidden)]`) but are public by necessity of cross-crate sharing.
External callers that want lower-level access to RPC envelope
construction can use them; the naming convention signals that the
interface is internal to the capability triplet.

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`TraceClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only callers with no `erly-node-blocking` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_trace_blocking`, **shipped**; hosted
  on `erly-node-blocking` per ADR 0025). When a
  caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid. The tracer port stays as its own dedicated
  TCP channel regardless of which constructor is used --
  by design, matching OTP's `dbg:tracer(port, _)` shape. Trace
  traffic is high-volume and mostly binary; routing it through
  dist as pid-targeted messages (the `dbg:tracer(process, Pid)`
  shape) would impose per-message dist framing, atom-cache
  header, and mailbox-enqueue overhead that defeats the
  port-based design. A future caller wanting pid-correlated
  trace data would reach for a separate verb (e.g.
  `Node::start_trace_blocking_message_tracing`); that's a different
  data-plane shape, not something to retrofit into
  `Node::start_trace_blocking`.

Both constructors share the rest of the public surface
(trace, peer, close, the `TraceSession` iterator); state-machine
logic does not branch on which constructor was used.

### Recipe shape

```text
pub struct Recipe {
    /// MFA patterns to enable call-tracing on. Empty means
    /// "do not enable call tracing"; the recipe might still
    /// be useful for `send` / `'receive'` flag tracing only.
    pub patterns: Vec<Pattern>,

    /// Process selector. Maps to `dbg:p(PidSpec, Flags)`.
    pub processes: ProcessSelector,

    /// Per-process trace flags (call, send, receive, procs,
    /// running, garbage_collection, ...). When no event flag is
    /// set (ignoring modifiers `timestamp` and `arity`) and
    /// `patterns` is non-empty, `c` (`call`) is included at encode
    /// time; documented behaviour.
    pub flags: ProcessFlags,

    /// Hard limits. v0.1 enforces these client-side: the
    /// session stops on the first to fire.
    pub limits: Limits,
}

pub enum Pattern {
    /// `dbg:tp(M, F, A, [{'_', [], Action}])` shape.
    Mfa {
        module: Atom,
        function: Atom,
        /// OTP caps arity at 255; `Recipe::validate` rejects larger values
        /// before trace setup starts.
        arity: u32,
        action: PatternAction,
        scope: PatternScope,
    },
    /// `dbg:tp(M, '_', '_', Action)`-style wildcard on functions.
    ModuleWildcard {
        module: Atom,
        action: PatternAction,
        scope: PatternScope,
    },
    /// `dbg:tp(M, F, '_', Action)` / `dbg:tpl(M, F, '_', Action)` --
    /// wildcard over all arities of a named function. Fills the gap
    /// between `Mfa` (concrete arity) and `ModuleWildcard` (function
    /// and arity both `'_'`).
    FunctionWildcard {
        module: Atom,
        function: Atom,
        action: PatternAction,
        scope: PatternScope,
    },
}

/// Trace-pattern scope: maps to `dbg:tp` (Exported) vs
/// `dbg:tpl` (Local). Independent of the pattern's action.
pub enum PatternScope {
    /// `dbg:tp` -- only globally callable functions.
    Exported,
    /// `dbg:tpl` -- both local and exported call sites.
    Local,
}

pub enum PatternAction {
    /// `[{'_', [], []}]` -- count call only.
    Default,
    /// `[{'_', [], [{return_trace}]}]` -- emit return value.
    ReturnTrace,
    /// `[{'_', [], [{exception_trace}]}]` -- emit on exception.
    ExceptionTrace,
    /// A non-empty proper match-spec list or one of dbg's built-in
    /// aliases: c, x, cx, caller_trace, exception_trace, or
    /// caller_exception_trace. Encoded and forwarded verbatim.
    Raw(Term),
}

pub enum ProcessSelector {
    All,
    Existing,
    New,
    /// Must contain at least one pid. `Recipe::validate` rejects an
    /// empty list before any remote trace setup begins.
    Pids(Vec<Pid>),
}

// ProcessFlags is a small Copy struct of trace flags; standard derives apply.
pub struct ProcessFlags {
    pub call: bool,
    pub send: bool,
    pub recv: bool,
    pub procs: bool,
    pub running: bool,
    pub garbage_collection: bool,
    pub timestamp: bool,
    pub arity: bool,
}

// Limits is a small Copy struct of session bounds; standard derives apply.
pub struct Limits {
    /// Maximum number of trace events before auto-stop.
    /// `None` is unbounded; not recommended.
    pub max_events: Option<u64>,
    /// Wall-clock cap. `None` is unbounded.
    pub max_duration: Option<Duration>,
    /// Maximum timeout per `next_event` read. Each read is
    /// tightened to the remaining `max_duration`. `None`
    /// leaves reads unbounded only when `max_duration` is
    /// also `None`; otherwise the remaining duration
    /// supplies the timeout. `Limits::validate()` rejects
    /// when both limits are `Some` and
    /// `read_timeout > max_duration`
    /// (see *Behavioural guarantees*).
    pub read_timeout: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_events: None,
            max_duration: None,
            read_timeout: Some(Duration::from_secs(5)),
        }
    }
}

pub struct TraceSummary {
    pub events_seen: u64,
    pub stop_reason: StopReason,
    pub duration: Duration,
}

pub enum StopReason {
    /// `max_events` reached.
    MaxEvents,
    /// `max_duration` elapsed.
    MaxDuration,
    /// Remote tracer closed the TCP socket (orderly).
    RemoteClosed,
    /// Caller invoked `stop()`.
    UserStop,
    /// Transport or RPC error; see `TraceClientError`.
    Error,
}
```

### Error type

```text
#[derive(Debug)]
pub enum TraceClientError {
    /// Connect / dist-handshake failure during `TraceClient::connect`.
    Connect(DistBlockingError),
    /// Mid-session control-plane error from the underlying `Adapter`.
    /// For the default `DistConnection` adapter this wraps a
    /// `DistBlockingError`; tests may surface their mock's own error
    /// type through the same variant.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// Remote RPC error: `{badrpc, Reason}` envelope from `rpc:call/4`.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// RPC reply was an unexpected shape.
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Remote `dbg:tp` / `dbg:p` / `dbg:tracer` returned `{error, _}`.
    RemoteRefused { call: &'static str, reason: Box<Term> },
    /// A `{matched, Node, 0, Else}` 4-tuple inside the `{ok, [...]}` reply
    /// from `dbg:tp` / `dbg:tpl` / `dbg:p` -- per-node pattern refusal.
    TracePatternRefused { call: &'static str, node: Box<Term>, rpc_error: Box<Term> },
    /// Tracer-port TCP setup failed (could not connect to the listen
    /// port the remote node reported).
    TracerListen(io::Error),
    /// Transport on the trace stream.
    TraceStream(TracerError),
    /// Caller supplied a recipe we cannot serialise (e.g. a
    /// `Pattern::Raw` with a non-list body, or an
    /// invariant-violating `Limits` configuration).
    InvalidRecipe(&'static str),
    /// The underlying connection did not negotiate `DFLAG_SPAWN`
    /// (erpc methods require it). `SpawnNotNegotiated` is re-exported
    /// at the crate root so callers need not add `erly-rpc` directly.
    SpawnNotNegotiated(SpawnNotNegotiated),
    /// The remote node closed the dist connection or the alias-reply
    /// was never seen, so the RPC can no longer be matched.
    RpcTimeout { call: &'static str },
    /// `Rpc::poll` returned `Status::Unknown` mid-session, indicating
    /// the dist channel went down between sending and receiving.
    NodeDown { call: &'static str },
    /// Caller-supplied `HandshakeIdentity` carried `creation == 0` (ADR 0012).
    ZeroCreation(ZeroCreation),
}
```

### Match-spec defaults

Whenever a recipe enables the `recv` (`'receive'`) flag,
`TraceClient::trace` automatically installs a node-discriminator
match spec on the remote node before issuing the `dbg:p` call:

```erlang
erlang:trace_pattern('receive',
    [{ ['$1', '_', '_'], [], [{message, '$1'}] }],
    [])
```

The head pattern `['$1', '_', '_']` captures `[Node, Sender, Msg]`
(the three receive-head arguments per `dbg.erl:602` / OTP 28) and
binds `'$1'` to Node. The body action `{message, '$1'}` appends
Node as the 5th element of the trace tuple:
`{trace, Pid, 'receive', Msg, Node}`.

For the after-N timeout branch, ERTS passes `am_clock_service` as
the from-arg; the Node slot surfaces as the atom `clock_service`.
For real message consumption, Node is the actual node atom (e.g.
`nonode@nohost` or `node@host`). Callers distinguish the two
cases by checking `Node == clock_service AND Msg == timeout`; the
AND-Msg condition rules out `time_offset` monitor messages, which
also originate from clock_service but carry a 5-tuple `'CHANGE'`
payload, not a bare `timeout` atom.

The match spec is global per node and idempotent. It is installed
for every receive-enabled session because `dbg:stop()` clears
send/receive patterns; caching installation across sequential
sessions would leave later sessions without the discriminator.

The motivation and OTP-level verification are in
`docs/upstream-issues.md` (receive-trace timeout-path
disambiguation).

### Behavioural guarantees

1. **No leaked tracer state on graceful exit.** On
   `Drop` of `TraceSession`, whether the caller ran
   to a limit-hit, called `stop()`, panicked with the
   session live, or just let it fall out of scope, the
   destructor issues `dbg:stop()` over RPC and
   closes the tracer-port TCP. On `Drop` of `TraceClient`,
   the dist socket closes. Naive RPC drives `dbg:tracer`
   / `dbg:tp` / `dbg:p` directly: the legacy `dbg:start/1`
   code path (`dbg.erl:1798`) does not install a monitor
   on the calling process, so the transient RPC worker
   dying does not tear down the tracer (verified
   empirically against the canonical OTP toolchain; see
   *Notes on design choices*). The DOWN handler at
   `dbg.erl:1944` only fires for the OTP 27+
   `session_create/1` path, which v0.1 does not use.
2. **`kill -9` of the local process leaks remote trace
   state, with bounded queueing.** Documented limitation.
   *(Predicted, not exercised in single-node CI; the
   driver-survives-kill-9 behaviour was verified empirically
   via xtask oracle experiments, not by a test in this
   crate.)*
   If the Rust process running `TraceClient` is hard-killed
   without Drop running, the dbg server, the trace-ip-drv
   port, and the active trace patterns all stay alive on
   the remote. The C driver's `close_client/1`
   (`erts/lib/runtime_tools/c_src/trace_ip_drv.c:743`)
   reverts the port to listen mode on TCP close --
    meaning the port driver does NOT die with the caller,
    and a future client can reconnect to the same port and
    drain the queued events. Trace events emitted in the
    meantime queue in a bounded driver-side ring (default
    200 slots, drop-oldest mode); memory growth is bounded,
    but the trace patterns themselves persist until any
    operator runs `dbg:stop()`. This falls under the
    trust model's same-access caveat. A linked-anchor
    pattern that would propagate a dist-EXIT signal into a
    remote `dbg:stop()` is tracked as a known gap (see
    *Out of scope - Known gaps*); the reconnect-and-drain
    shape is queued separately as a recovery primitive.
3. **`TraceClient` survives `TraceSession` errors.** A
   transient error mid-session (a malformed event in the
   stream, a remote `RemoteRefused` on a follow-up
   pattern call) ends the session and yields the error to
   the caller, but does not invalidate the parent
   `TraceClient`. The next `trace()` on the same `TraceClient`
   spawns a fresh anchor and starts cleanly. Errors at the
   dist control plane (`Adapter(_)`, `Connect(_)`) *do*
   invalidate `TraceClient`; the caller must reconnect.
4. **Limits are mandatory in spirit.** `Limits::default()`
   sets `read_timeout: Some(Duration::from_secs(5))` (not
   `None`); `max_events` and `max_duration` default to
   `None`. The crate documentation states "an unbounded
   session is dangerous; provide at least one of
   `max_events` or `max_duration`." We do not refuse
   construction for an all-`None` recipe, escape valve
   for advanced callers, but the rustdoc on `Limits`
   calls it out plainly. Construction enforces the
   invariant `read_timeout <= max_duration` when both are
   set, returning `InvalidRecipe` otherwise. Before every
   read the socket timeout is tightened to the remaining
   `max_duration`, including when `read_timeout` is `None`,
   so a quiet stream stops at the wall-clock cap.
   `poll_event` returns `SessionPoll::Idle` on an idle read timeout
   while the duration budget remains. The caller can handle controls
   before reading again, including when only `max_events` is set.
   Partial frame headers and bodies are retained. `next_event` loops
   over idle ticks for callers that want to wait for an event or stop.
   `SessionPoll::Event` boxes the event to keep idle and stopped results
   small; `next_event` returns the unboxed event as before.
5. **Iterator is fused.** After `Iterator::next` yields
   `None` or `Some(Err(_))`, subsequent `.next()` calls
   return `None` (matching `erly-tracer-client`).
   `next_event` returns `Ok(None)` after stop, never
   recovering. No resync.
6. **Match-spec opacity.** We do not implement Erlang's
   match-spec compiler. Callers that want
   `dbg:fun2ms`-style ergonomics build their own helper, or
   we ship a separate `erly-match-spec` crate when a caller
   demands it. v0.1's `PatternAction::Raw(Term)` is the
   escape valve.

   **Footgun -- do NOT use dbg's `c` / `x` / `cx` shorthand
   atoms.** `dbg.erl` (verified at `dbg.erl:2790-2811` against the
   mise-pinned OTP toolchain) registers three built-in patterns
   under both their long names and shorthand atoms for `dbg:tp/4`.
   The shorthand names do not match the obvious reading:
   - `c`  -> `[{'_', [], [{message, {caller_line}}]}]` (`caller_trace`)
   - `x`  -> `[{'_', [], [{exception_trace}]}]`
   - `cx` -> `[{'_', [], [{exception_trace}, {message, {caller_line}}]}]`
     (`caller_exception_trace`)

   In particular `c` is **not** "count call only" -- it injects a
   `{caller_line}` message action, so every traced call carries the
   caller MFA in the event payload. (`PatternAction::Default` above
   is the real "count call only", `[{'_', [], []}]`.) These atoms
   are dbg-internal aliases, not a public match-spec vocabulary;
   the `PatternAction` variants here encode the **literal**
   `[{'_', [], <body>}]` match spec rather than relying on them.
   Anyone extending this crate (or wrapping dbg elsewhere) should
   do the same -- the literal wire shape is the authority. This
   bit the first cut of the live tracer (a `c`-means-count
   assumption), caught at chunk-boundary review.
7. **One concurrent session per `TraceClient`.** The borrow on
   `TraceSession<'a>` makes this a compile-time constraint.
   Multiplexed sessions are blocked on the OTP 27+ session-based
   path (legacy `dbg` is single-global-tracer by design; see
   *Deferred*); single-session is the right starting shape
   regardless (matches `dbg` on a single-tracer node).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `RpcEnvelope`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the
  `with_adapter` argument; `ZeroCreation` is an error-variant payload;
  `RpcEnvelope` is a public encoder's return type.
- `Atom`, `NodeName`, `Pid` (from `erly-symbols`) -- the identity types
  this crate's public signatures take and return.
- `TracerError` (from `erly-tracer-client`) -- the `TraceStream` error
  payload.

## Out of scope

### Out of domain

- **Match-spec compilation (`dbg:fun2ms` shape).** Erlang's
  match-spec compiler is a parse_transform; replicating it
  in Rust is a separate language-tooling crate, and a poor
  fit for "live tracing". Callers compose
  `PatternAction::Default` / `ReturnTrace` /
  `ExceptionTrace` for the common cases or hand a `Raw(Term)`
  for anything bespoke.
- **Multi-node fan-out.** "Trace this MFA across all nodes
  in the cluster" composes `erly-cluster` for membership
  with one `TraceClient` per node. This crate stays
  single-node.
- **Cooperative tracing across other operators.** If another
  shell on the same node is already running `dbg:tracer/0`,
  our `dbg:tracer/2` call returns
  `{error, already_started}` and we surface that as
  `RemoteRefused`. We do not multiplex across operators;
  that is the OTP 27+ session-based API's job (deferred).
- **Salsa, async.** ADR 0002 / 0003. Foundation crates do
  not log; protocol crates stay sans-io. This crate is Layer 5
  (I/O-allowed, sync). The async sibling has shipped as
  `erly-trace-tokio` (Status: ready, v0.1) and shares the recipe
  shape and event stream via the `_recipe_internals` helpers.
- **Logging.** Foundation rule: return data, don't log.
  Diagnostic info is in `TraceSummary` and `TraceClientError`.
- **Authentication / TLS for the tracer-port channel.** dbg's
  IP transport is plain TCP. Same treatment as
  `erly-tracer-client`: the caller layers TLS in front of
  the Read source if a deployment shape needs it. We do
  not bake it in.
- **Active-mode TCP for the tracer port.** Passive reads
  are sufficient and align with `erly-tracer-client`.
- **Drop-frame as fatal.** OTP's `dbg` IP tracer emits drop
  frames (Op==1) when its internal queue overflows.
  `erly-trace-events` types those as `TraceEvent::Drop(N)`;
  this crate forwards them to the caller rather than
  treating them as fatal. Drop frames are evidence of
  recipe overload; the caller decides whether to stop.
- **Dist-channel reconnection / backoff.** If the dist
  channel drops mid-session, the session ends: the remote
  `dbg` state is global and the in-flight `TraceSession`'s
  borrow is bound to the dead adapter. Resuming is a fresh
  `trace()` call on a new connection, which the caller
  composes. Reconnection/backoff policy is the connection
  layer's responsibility (`erly-erldist-blocking`,
  `erly-dist-pool-blocking`), not the tracer's; same
  posture as the rest of the live-node family.

### Deferred (with engineering reason)

- **OTP 27+ session-based `trace:*/N` BIFs.** Session-based
  `trace:*` would give cleaner isolation from other operators
  sharing the node (a real win for the tool-builder story) and
  is the natural substrate for multiplexed sessions. *Engineering
  reasons:* (1) the session API is explicitly experimental
  upstream (`dbg.erl:242-243`: "The session functionality is
  experimental in Erlang/OTP 27 and may change in future
  releases without notice"); building typed wrappers around an
  unstable API risks breakage across OTP releases. (2) This
  crate's peer-OTP floor is 26.0+, where the session API is
  unavailable; using it requires peer-version detection plus a
  dual encoding inside `Recipe`. The v0.1 legacy `dbg` path
  already covers graceful cleanup (Behavioural guarantee #1).
  The session-based path is a v0.2 follow-on (likely a
  `Recipe::session_aware()` builder option) once the upstream
  API stabilises or the peer floor moves to 28+.
- **Reconnect-and-drain recovery primitive.** The `trace_ip_drv`
  C driver reverts to listen mode on TCP close and queues
  subsequent events in a bounded ring; a future client can
  reconnect to the same port and drain. v0.1 does not surface a
  "reconnect to an existing TraceClient session" API. *Engineering
  reason:* a real reconnect API needs to surface "did we miss
  events?" (a drop-counter the driver exposes but the wire
  framing does not propagate as a typed field) and "where in the
  stream are we?" (the protocol has no built-in cursor). Both
  require upstream `erly-tracer-client` / `erly-trace-events`
  extensions before this crate can compose them honestly.
- **Multiple concurrent sessions per `TraceClient`.** v0.1 is
  one session at a time (compile-time enforced by the borrow).
  *Engineering reason:* multiplexing requires a
  tracer-process-per-session pattern that the OTP 27+
  session-based API was designed for; the legacy `dbg` API is
  single-global-tracer by design (one `dbg` registered process
  per node), so doing multiplexing under it is fighting the
  model. Blocked on the session-based path above.

### Speculative ergonomics (no functional gap)

These wait for a concrete authoring use case to anchor the API
shape. The functional surface they would sugar over is complete
today; per `docs/stewardship/scope-and-completeness.md` (§
"Where 'no caller yet' *is* a valid wait"), "no caller yet"
is a valid reason to defer convenience layers.

- **Built-in match-spec helpers (capture-arg-N, count-only,
  rate-limit-action).** Convenience builders that emit raw match
  specs for common idioms. `PatternAction::Raw(Term)` is the
  escape valve and already lets a tool builder hand-assemble any
  `[{Head, Conds, Actions}]` tuple the match-spec language
  supports (the 15+ match-spec action terms in `dbg.erl:2790-2811`
  are all reachable through it). The open design question is the
  API form (`capture_arg(N)` vs `MatchSpecBuilder::with_capture(N)`)
  and the right coverage set; picking a shape without a recipe
  author in the loop risks a costume API.
- **Active-mode follow / push-style callback.** v0.1's iterator
  pull model is what `erly-tracer-client` exposes. A push-style
  API (`on_event(closure)`) is a trivial wrapper over the
  iterator; layering it now would add a single-user abstraction
  with no caller asking for it.
- **Capture remote `process_info` snapshot at session start.**
  Useful for cross-referencing pids in the trace stream against
  process names. The capability composes cleanly today via
  `erly_cluster::process_info`; baking a snapshot helper in here
  would duplicate that surface and couple this crate to a
  higher layer. Open question #4 tracks whether a thin
  convenience method earns its place once a tool builder
  composes the two and reports the friction.

### Known gaps (in-domain, not yet implemented)

The `Status: ready` claim is in tension with these gaps. They
are in-domain by the tool-builder test but did not block the
v0.1 release; a future release should close them or reclassify
them with a concrete engineering blocker.

- **Linked-anchor cleanup for `kill -9` recovery.** A long-lived
  process spawned on the remote (`rpc:call(Node, erlang, spawn,
  [Fun])`), linked over dist, that traps EXIT and runs
  `dbg:stop()` when the dist channel drops. This closes the
  kill-9 leak documented in Behavioural guarantee #2 within
  `net_ticktime` (~60s default). The foundation primitive now
  exists: `erly-anchor` (Status: ready, v0.1) is purpose-built
  for cleanup-on-disconnect, and the integration is no longer
  blocked on a foundation-side dependency. The previous
  deferral reason ("the same-access caveat covers this case")
  is weak: kill-9 of the *local* process is an operational
  scenario, not a malicious-peer case, and the leaked trace
  state is on a trusted peer. A tool builder running an
  unattended soak harness or long-running observability agent
  would expect the kill-9 window to close. No concrete
  engineering blocker remains; this is implementation work that
  should land in a follow-on release. See *Cross-references*
  for the `erly-anchor` integration shape.

### Deferred (benchmarks)

- **Criterion benchmarks.** Per the deferred-benchmark pattern
  (ADR 0015). The hot path here is per-event framing, owned by
  `erly-trace-events` / `erly-tracer-client`. The trigger is a
  sustained-throughput workload that pressures iterator
  overhead, not a speculative budget.

## Definition of done for v0.1

- `TraceClient::connect`, `TraceClient::trace`, `TraceClient::peer`,
  `TraceClient::close`, `TraceClient::rpc_timeout`, and
  `TraceClient::set_rpc_timeout` implemented as documented.
- `TraceSession` with `next_event`, `poll_event`, `stop`, `Iterator`, and
  `Drop` impls; `Drop` issues best-effort cleanup RPC.
- `Recipe`, `Pattern`, `PatternAction`, `ProcessSelector`,
  `ProcessFlags`, `Limits`, `SessionPoll`, `TraceSummary`, `StopReason`,
  `TraceClientError` defined.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`,
  with explicit edges to `erly-rpc` (4),
  `erly-rpc-blocking` (5), `erly-erldist` (4),
  `erly-erldist-blocking` (5), `erly-tracer-client` (4),
  `erly-trace-events` (3), `erly-symbols` (1),
  `erly-etf` (2). Same-layer edges to
  `erly-rpc-blocking` and `erly-erldist-blocking` per
  ADR 0009. The cookie value flows through `connect()`'s
  `cookie: &str` parameter (matching
  `erly-erldist-blocking::connect`); no direct dep on
  `erly-cookie`. Callers that read cookies from disk
  wire `erly-cookie` themselves.
- Unit tests:
  - Recipe -> `dbg:tp` / `dbg:p` argument encoding (golden
    ETF blobs covering each `PatternAction` variant, each
    `PatternScope` variant, and each `ProcessSelector`
    variant).
  - Limits enforcement: `max_events` stops after exactly N;
    `max_duration` stops within tolerance; idle read timeouts
    poll until an event or the wall-clock cap, which stops
    with `MaxDuration`; partial frames survive timeouts;
    constructor rejects
    `read_timeout > max_duration`.
  - `Drop` path issues the cleanup RPC: assertion via a
    fake control-plane `Adapter` (the `erly-cluster`
    pattern -- mock adapter that records sent envelopes).
  - Recipe validation: out-of-range MFA arities, invalid
    `Pattern::Raw(Term)` values, and an empty
    `ProcessSelector::Pids` return `InvalidRecipe` before any remote
    setup RPC.
- Integration test against the mise-pinned OTP toolchain:
  spawn an Erlang escript that boots a small
  named node, run a recipe (`{lists, seq, 2}` with
  `ReturnTrace`, max_events=10), assert we receive 10
  events of the expected shape, then assert the node has
  no residual trace state. **Important**: the OTP 28
  trace-sessions split makes legacy
  `erlang:trace_info/2` blind to dbg's session; the
  post-condition probe uses `trace:session_info/1` plus
  `dbg:get_tracer/0` (returns `undefined` after
  `dbg:stop()`). Second scenario: explicit `stop()`
  mid-session clears trace state within one RPC
  round-trip (graceful path). Reference experiments at
  `crates/xtask/oracles/trace-blocking/dbg-lifecycle-*.erl`.
- No separate oracle file. Per ADR 0016 (adapter-crate
  oracle carve-out), the wire-format oracle is owned by
  `erly-trace-events` and `erly-etf`. This crate's
  added value over those is recipe encoding (covered by
  the golden-ETF unit tests) and lifecycle wrapping
  (covered by the integration test pair). Format-decoder
  bias risk is upstream; lifecycle correctness is exercised
  end-to-end.
- Per-error-variant unit tests (`UnexpectedReply`,
  `RemoteRefused`, `InvalidRecipe`). Setup reply validation accepts
  only OTP's `matched` and `saved` list-item forms and reports the
  offending term for malformed items.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated
  from `candidate` to `v0.1 ready` (or `shipped`).

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access
caveat applies: the user can already break their own node;
this crate is not tuned to defeat a malicious peer. RPC
replies are typed-error-mapped (no panics on malformed
remote responses). Trace-stream bytes inherit
`erly-tracer-client`'s framing trust model. The
`PatternAction::Raw(Term)` escape valve is operator-trusted
input -- a malformed match spec produces
`RemoteRefused { call: "trace_pattern", .. }`, surfaced as a
typed error, not a panic.

The `dbg:tracer/2` call we use to start the IP tracer
allocates a port locally on the remote node and reports it
back. We trust the reported port and immediately connect to
it; in a hostile network this would be a man-in-the-middle
opportunity, but per the trust model that is out of scope.

## Performance budget

- Workload: live tracing of a running node. Per-event
  steady-state throughput is bounded by:
  1. The traced workload's call rate (the caller-controlled
     dimension).
  2. `erly-trace-events` per-frame ETF decode cost.
  3. The TCP-socket buffer pressure on the tracer port.
- Budget: per-event overhead from this crate (limits check
  + iterator state) under 10 microseconds; the dominant
  cost is the inherited per-event framing. The tracer socket
  is buffered so header and body reads are coalesced rather
  than each forcing a socket syscall.
- Memory: O(in-flight TCP buffer); the iterator does not
  buffer events. `Limits::max_events` does not retain past
  events; it just counts.
- "Don't be embarrassing": a recipe targeting
  `lists:foldl/3` on a workload doing 10000 calls/sec
  delivers events without the iterator becoming the
  bottleneck.
- Benchmarks: deferred per ADR 0015. Trigger: a
  sustained-throughput workload that pressures
  iterator overhead.

## Test strategy

- **Recipe encoding** (`tests/recipe_encoding.rs`): golden ETF
  blobs for each `PatternAction` variant, each `PatternScope`
  variant, each `ProcessSelector` variant, limits encoding, and
  `Pattern::Raw(Term)` validation.
- **Cleanup** (`tests/cleanup.rs`, 3 tests): `Drop`
  issues the `dbg:stop` RPC; explicit `stop()` issues
  it immediately; double-cleanup is harmless (no extra RPC
  envelope).
- **BadRpc routing** (`tests/badrpc_routing.rs`, 2 tests):
  `{badrpc, Reason}` reply surfaces as
  `TraceClientError::BadRpc`.
- **NodeDown routing** (`tests/nodedown_routing.rs`,
  1 test): dist channel close during a pending RPC surfaces
  as `TraceClientError::NodeDown`.
- **Adapter errors** (`tests/adapter_errors.rs`):
  `MockAdapter::failing()` surfaces `TraceClientError::Adapter`
  on send failure, invalid recipes send nothing, and a configured
  control-plane timeout surfaces `TraceClientError::RpcTimeout`.
- **Recv-flag match-spec** (`tests/recv_flag.rs`, 2 tests):
  setting the `recv` global flag installs a `receive`
  match-spec via `erlang:trace_pattern('receive', MatchSpec, [])`
  during `start()`; omitting `recv` skips the receive
  match-spec RPC.
- **Real-OTP integration** (`tests/realotp.rs`, 3 tests):
  happy-path iterate-to-completion, explicit stop
  mid-session, post-condition trace state cleared. Uses
  `OtpFixture::start(...) -> Option` returning `None` when
  the OTP toolchain is absent; no `#[ignore]`.
- **Inline unit tests**: `src/session.rs` covers
  `is_badrpc` detection and reply parsing:
  `check_trace_pattern_reply_*`, `check_setup_reply_*`,
  `parse_listen_port_reply_*`, configured socket read
  timeouts, remaining-duration tightening, idle polling through
  `MaxDuration`, partial-header and partial-body recovery using
  captured frames over local TCP sockets, and truncated-socket errors
  before and after the duration cap.
  Polling tests cover idle ticks without a duration limit, whole events
  after partial-frame idle ticks, and `Stopped` at the duration cap.
  `src/limits.rs` covers `Limits` enforcement for
  max_events, max_duration, effective read timeouts, and
  unbounded sessions. `src/error.rs` covers
  `TraceClientError::Display` correctness.
- **No separate oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out): the wire-format and event-shape oracles are owned by
  `erly-trace-events` (which inherits `erly-etf`'s
  oracle); erly-trace-blocking's value-add is recipe encoding
  and lifecycle ownership, neither of which carries the
  format-decoder bias risk that motivated ADR 0008. The
  golden-ETF unit tests exercise recipe encoding
  exhaustively; the integration test exercises lifecycle
  end-to-end.
- **No fuzz target.** The wire-format fuzzing risk is owned
  by `erly-trace-events` and `erly-etf`; this crate adds
  recipe encoding (a fixed enumeration the unit tests
  cover) and lifecycle wrapping (covered by the integration
  tests).
- **No proptest at v0.1.** Recipe combinatorics are small
  enough to enumerate in unit tests; the hot path's
  per-byte property tests live in the upstream parsers.
  Lands when a recipe surface gap surfaces.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` and a
`TracerClient`, both blocking-I/O. Std-only plus
`erly-symbols`, `erly-etf`, `erly-trace-events`,
`erly-rpc`, `erly-rpc-blocking`, `erly-erldist`,
`erly-erldist-blocking`, `erly-tracer-client`, and
`thiserror`. No tokio, no async-std, no salsa, no
logging. `Send` (the underlying adapters are `Send`);
not `Sync` (one caller per session, by design).

## Open questions

1. **Recipe-level vs session-level limits.** `Limits` is on
   `Recipe`. An alternative is a builder on `TraceSession`
   so the same recipe can be reused with different limits.
   v0.1 keeps it on `Recipe` for symmetry with redbug;
   revisit if a caller's pattern demands the split.
2. **Auto-stop on first drop frame.** A drop frame is
   evidence of overload. Should `TraceSession` auto-stop on
   the first drop, or surface drops to the caller and let
   them decide? v0.1 forwards to the caller (least
   surprising); if a tool builder regularly wants
   "stop-on-first-drop", a `Limits::max_drops: Option<u64>`
   knob is the natural addition.
3. **Naming of the OTP 27+ session-based path.** When that
   path lands, the name `Recipe::session_aware()` collides
   with the `TraceSession` type. Rename one of them at
   that point; not worth pre-deciding.
4. **`process_info` snapshot integration.** Cross-referencing
   pids in the event stream against names is a recurring
   need; whether this lands inside this crate as a
   convenience method or stays as a caller-side
   composition over `erly_cluster::process_info` is
   open. v0.1 stays composable; revisit when a tool builder
   composes the two and reports the friction (see
   *Speculative ergonomics*).
5. **`stop()` summary lost on cleanup error.**
   `TraceSession::stop` returns
   `Result<TraceSummary, TraceClientError>`, so a cleanup-RPC
   failure discards the partial summary (`events_seen`,
   `duration`) the caller might still want. Candidates for a
   future API: return `(TraceSummary, Result<(), _>)`, or split
   into `into_summary` + `cleanup`. Not earned at v0.1; revisit
   when a caller needs the partial summary on the error path.
## Notes on design choices

- **Lifecycle ownership in Rust, not on the BEAM.** The
  natural temptation is to build a small Erlang gen_server
  on the remote that owns trace lifecycle and reports back.
  We deliberately do not: that would require shipping
  bytecode on the remote, which is its own trust decision
  and version-skew problem. Instead, the Rust side issues
  primitive `dbg:tp` / `dbg:p` / `dbg:tracer` calls and
  owns the lifecycle in Rust. Tradeoff: less robust to
  `kill -9`; gain: zero remote-state shipping, zero
  version-skew risk against the supported OTP range.
- **Naive RPC is sufficient for graceful cleanup
  (verified empirically).** An earlier draft of this
  scope doc proposed a remote anchor-process pattern on
  the theory that `dbg.erl:1944`'s parent-DOWN handler
  would tear down tracing as soon as the transient RPC
  worker exited. Two direct experiments against the
  canonical OTP toolchain (process tracer at
  `crates/xtask/oracles/trace-blocking/dbg-lifecycle-process-tracer.erl`;
  ip-port tracer at
  `dbg-lifecycle-ip-port-tracer.erl`) showed the dbg
  server stays alive, the session stays in dbg's process
  dictionary, and trace events flow normally after each
  RPC worker exits. Source-code verification confirms
  the cause: legacy `dbg:start/1` (`dbg.erl:1798`) does
  *not* call `erlang:monitor(process, Parent)` -- only
  the OTP 27+ `session_create/1` path (line 251)
  installs that monitor, and `dbg:tracer/0,2` does not
  go through it. The line-1944 DOWN clause is
  unreachable on the legacy path. The ip-port
  experiment additionally confirmed the
  `trace_ip_drv` C driver's listen-mode revert on TCP
  close: the port survives caller disconnect and a
  fresh client can reconnect to drain the queue. v0.1
  ships the naive design; the linked-anchor pattern that
  closes the kill-9 leak is tracked as a known gap (see
  *Out of scope - Known gaps*), now that `erly-anchor`
  provides the foundation primitive.
- **Iterator over callback.** `dbg`'s tracer-process model
  is callback-driven; redbug's UX is callback-driven. We
  picked iterator-pull because it composes with Rust's
  borrow-checked lifetimes and `Drop` cleanup, and a
  callback wrapper is trivial to layer on. The opposite
  layering (iterator on top of callback) requires an
  extra channel.
- **`dbg`-level primitives, not `erlang:trace/3`-level
  primitives.** `dbg` is itself a layer above
  `erlang:trace/3`; using `dbg` gives us the file/port
  tracer for free. We do not surface raw `trace/3` for
  v0.1; if a caller needs the lower-level API for
  meta-tracing, they can add it as a sibling crate. ADR
  0008's view-crate inheritance does not strictly apply
  (this is a wrapper, not a view), but the same logic
  motivates: the canonical reference is `dbg.erl`, not
  `erlang.erl::trace/3`, for the recipe-style use case.
- **Match-spec terms rather than match-spec strings.** We
  accept `Pattern::Raw(Term)` -- already-encoded ETF -- so
  callers building patterns programmatically (e.g. from
  a UI) skip a string-parse round-trip. The `dbg:fun2ms`
  shape (Erlang fun -> match spec at compile time) is not
  available to us; declining match-spec compilation is the
  larger out-of-scope decision.
- **`dbg`'s IO routes to `user`, not `group_leader()`.**
  Load-bearing reason this crate does **not** need the
  `bootstrap_default_gleader` pattern that `erly-eprof-blocking`
  and `erly-fprof-blocking` adopt (see
  `docs/stewardship/capability-family-shape.md` *Group-leader
  handling at connect time*). The dbg server inherits the
  rex worker's `group_leader()` exactly the way eprof and
  fprof do -- our synthesised `self_pid` becomes its GL.
  But every IO call in the dbg loop targets the registered
  atom `user` explicitly (`lib/runtime_tools/src/dbg.erl:
  1957, 1971, 2024, 2167-2185`), bypassing
  `group_leader()` entirely. `user` is the peer-side
  `user_drv` process, alive on both `-noshell` and shell
  modes. The bug class doesn't manifest. **If extending
  this crate's surface ever requires routing IO through
  `group_leader()` (e.g. exposing a `dbg:p_format`-style
  helper we don't have today), `bootstrap_default_gleader`
  becomes mandatory.** Treat the present routing as a
  load-bearing invariant, not an incidental choice.
- **Layer 5 vs layer 6.** `erly-tracer-client` and
  `erly-rpc` are layer 4; `erly-erldist-blocking` is
  layer 5. We sit at 5 with a same-layer edge to
  `erly-erldist-blocking` (per ADR 0009) because this
  crate is adapter-flavoured: it owns a `DistConnection`
  directly, drives the trace lifecycle in lockstep with
  the dist control plane, and surfaces dist-level errors
  to the caller. Layer 6 (where `erly-cluster` sits)
  is the analysis-and-toolkit tier that *consumes*
  adapters; bumping `erly-trace-blocking` there would
  require an indirection (a trait abstraction over the
  blocking and any future async dist adapter) without
  gaining any layering hygiene -- the trait shape
  already exists for `erly-cluster` and would be the
  right home if a future async path forces it.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). The
  `Adapter` generic on `TraceClient` accepts either transport
  without code change at the call site.
- **Cleanup on disconnect (high relevance).** `dbg`'s peer-side
  state -- tracer port, trace patterns, per-process flags --
  outlives a hard-killed caller (see Behavioural guarantee
  #2). `erly-anchor` is the foundation primitive for this:
  spawn a remote anchor process linked over dist that runs
  `dbg:stop()` on EXIT, and the kill-9 leak window
  shrinks to `net_ticktime`. This is the same shape tracked
  under *Out of scope - Known gaps* as "linked-anchor cleanup
  for kill -9 recovery"; the building block has shipped, so
  the integration is no longer blocked on a foundation-side
  dependency and is implementation work for a follow-on
  release.
- **Multi-peer.** Drive multiple `TraceClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide tracing. The
  "multi-node fan-out" item that *Out of scope - Out of
  domain* defers to `erly-cluster` membership composes
  naturally with `erly-dist-pool-blocking` for the connection side.
- **Discovery + fan-out.** `erly-cluster-strategy` /
  `erly-cluster-fanout` for "trace this MFA across every
  cluster member"; composes with the single-node
  `TraceClient` surface here.
- **Connection health.** `DistConnection::health_check` /
  `stats` / `lifecycle_events()` for observability around
  long-running trace sessions; particularly useful for soak
  harnesses where session duration is measured in hours.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension on the control plane; the
  trace stream itself flows over the tracer port (separate
  socket owned by `erly-tracer-client`).
