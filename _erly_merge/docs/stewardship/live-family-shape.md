# Live-family buildout shape

Phase 9.5 introduces a cluster of "live" crates -- typed
wrappers around live-node queries and triggers, paired with
the static-output parsers from phase 9. The first crate
(`rizer-trace-live`) lands with a full scope doc; subsequent
crates (`rizer-{c,e,f}prof-live`, `rizer-msacc-live`,
`rizer-instrument-live`, runtime-only queries) follow the
same shape. ADR 0005 still requires a scope doc per crate,
but the shape is repetitive enough that scope docs that walk
the same ground from scratch end up drifting from each other.

This doc names the shape so each new live-family scope doc
starts from the same reference points. It is not a template
to copy verbatim: every crate has its own surface, its own
trust call, its own out-of-scope cuts. The shape is what
recurs.

## What every live-family scope doc declares

**Header.** Layer 5 (or 6 if it depends on `rizer-cluster`).
`Peer-OTP:` line per `peer-otp-range.md`.

**What this crate is.** Three-paragraph shape:
1. The wrapped BIF / module on the BEAM side.
2. The static-output parser this pairs with (or "no static
   counterpart" for runtime-only queries).
3. The consumer profile (tool builder or service developer) --
   who reaches for this crate, what tool or service are they
   building, why a layer-5 wrapper instead of hand-rolling RPC
   over `rizer-cluster`.

**Wire-layer composition.** Every live crate threads four
crates: `rizer-symbols` (identity), `rizer-etf` (term),
`rizer-rpc` (control plane), `rizer-erldist-blocking`
(transport). Crates that consume a bytestream over a
separate channel (trace events over `{ip, Port}`,
crashdump over a file path) add the relevant adapter:
`rizer-tracer-client`, `rizer-crashdump`. Each scope doc
names its dependencies explicitly in the layer-map entry.

**Public API shape.** Two patterns:

1. **Trigger-and-collect** (most live profilers + queries).
   One synchronous call returns the typed result:
   `pub fn collect(&mut self, args: Args) -> Result<Output, Error>`.
   The crate composes RPC calls under the hood, parses
   replies into the static-output type via the paired
   parser crate, and returns. No streaming, no lifecycle.
   Examples: `rizer-msacc-live`, `rizer-instrument-live`,
   `rizer-process-info`, `rizer-system-info`,
   `rizer-pg`, `rizer-global`, `rizer-net-kernel`,
   `rizer-supervisor`, `rizer-app-runtime`,
   `rizer-persistent-term`, the various `*-live` profilers
   that drive a one-shot run.

2. **Lifecycle-and-stream** (live tracing, live crash
   capture). A connection type owns the dist channel; a
   session type owns one operation's lifecycle. The session
   is `Iterator<Item = Result<Event, Error>>` and `Drop`
   issues cleanup over the connection. Examples:
   `rizer-trace-live`, `rizer-crashdump-trigger` (the
   in-progress-dump-file path).

A scope doc declares which pattern its crate follows in
the *Crate-wide shape* section.

**Entry points.** Three constructors per ADR 0024, each
serving a distinct consumer profile:

1. **`connect(local, peer, cookie, options) -> XLive`** --
   standalone Mode-A. The crate opens its own
   `rizer-erldist-blocking` connection, fabricates
   `LocalCaller` identity, and owns the adapter for the
   crate's lifetime. Simplest path; the right shape for
   one-shot tools and CLI invocations that hit one BIF
   family from one peer.

2. **`with_adapter(adapter, rpc, peer_info) -> XLive`** --
   caller-built adapter, fabricated identity. The first-class
   entry point for non-default transports. A consumer that
   wants TLS dist builds a `rizer_erldist_tls_blocking::
   TlsDistConnection` and hands it in; TLS does *not* live
   inside the `-live` crate. Also the entry point for
   test mocks (`MockAdapter`) and any bespoke `Adapter` impl.

3. **`with_node(&Node) -> XLive`** -- Node-bound identity,
   Node-owned adapter. Multiple `-live` clients from
   different BIF families share one dist connection through
   the Node; identity is real (per ADR 0022) so peer-side
   `process_info`, IO routing, and reply correlation are
   honest. The entry point for multi-family operator tools
   and long-running Rust-side services that participate as
   cluster peers.

A scope doc's *Entry points* section names all three; the
`with_node` line is marked `// requires rizer-node; lands
when first Node-hosted consumer materialises` if the crate
predates the implementation sweep.

**Group-leader handling at connect time.** Most live crates
need nothing here -- they target pure BIFs or pre-existing
gen_servers whose `group_leader()` was already set when the
peer node booted; rizer-rpc's `self_pid`-as-Gleader default
never propagates to anything that does IO. Crates that DO
need to bootstrap a real Gleader follow a single rule:

> **If the peer-side BIF chain spawns a process that
> outlives the rex worker AND that process later does
> `io:format/2` (no explicit `Fd`), the crate's `connect`
> MUST call `Rpc::set_default_gleader(Some(peer_user_pid))`
> with the peer-side `user` pid obtained via one
> `erlang:whereis(user)` RPC at session start.**

Without it, the spawned process inherits the rex worker's
`group_leader()` -- the synthesised `self_pid` -- and
subsequent `io:format/2` resolves `Fd` via `group_leader()`
to that dead pid, blocking forever on `io_request` /
`io_reply` (no monitor-fallback because the resolved-Fd path
doesn't monitor first). The `MONITOR_P_EXIT/noproc`
auto-reply in `rizer-rpc::Rpc::on_event` covers
monitor-with-fallback paths (`io.erl:1664-1685`
`execute_request`) but cannot rescue this one.

The eprof / fprof shape is the canonical case: `eprof:start/0`
and `fprof:trace/N` each spawn long-lived gen_servers that
inherit the worker's GL; their later `print_bp_mfa` /
`analyse/N` writes hit the dead pid. Both crates'
`connect()` bootstrap accordingly. `rizer-rpc::Rpc::
set_default_gleader`'s doc comment carries the verified OTP
cite chain.

The pattern has TWO known positive analogues -- crates that
look like they should hit the bug but don't, because their
IO routes around `group_leader()`:

- **`dbg` / `rizer-trace-live`.** `dbg:tracer/2` does spawn
  a long-lived server that inherits the worker's GL, but
  the dbg loop's IO calls explicitly target the registered
  atom `user` (`lib/runtime_tools/src/dbg.erl:1957, 1971,
  2024, 2167-2185`). `user` is the peer-side `user_drv`
  process, alive on both `-noshell` and shell modes. So
  the GL inheritance happens but never matters. **Do not
  change dbg's IO routing if extending trace-live's
  surface** -- the present design dodges the bug class.

- **`msacc:stats/0` / `rizer-msacc-live`.** msacc's data
  path is pure BIF reads (`erlang:statistics`,
  `erlang:system_flag`). The `msacc:print/N` family DOES use
  `io:format(group_leader(), ...)` (`lib/runtime_tools/src/
  msacc.erl:258`) but `rizer-msacc-live` does not expose
  `print/N` as RPC -- it parses the typed stats locally
  instead. **If a future revision adds `msacc:print` as an
  RPC, `bootstrap_default_gleader` becomes mandatory for
  msacc-live too.** Same goes for any new `-live` wrapper
  that adds a peer-side `io:format(group_leader(), ...)`
  call to its surface.

The audit (this session) walked all 16 other `-live` crates
and found zero additional bootstrap candidates beyond eprof
and fprof. New `-live` crates entering the family should run
the same audit before shipping: does the peer-side BIF chain
*either* spawn a worker-outliving process *or* call
`io:format/2` against an inherited GL? If yes,
`bootstrap_default_gleader` is mandatory.

**Cleanup story.** Even trigger-and-collect crates issue
cleanup RPCs (e.g. `cprof:stop()` after `cprof:analyse()`).
The scope doc states what cleanup runs and on which
condition. Lifecycle-and-stream crates state the
guarantee class:
- *Best-effort on graceful exit* -- naive RPC pattern
  (per the `rizer-trace-live` verification record at
  `dbg.erl:1798`'s `start/init` not installing a parent
  monitor on the legacy path); covers Drop / panic /
  graceful shutdown.
- *Bounded-by-net-ticktime on hard kill* -- requires the
  linked-anchor pattern; declared deferred unless an
  unattended consumer earns it.
- *Auto-cleanup via session machinery* -- requires OTP
  27+ session-based APIs; declared deferred for the
  legacy path.

**Test strategy.**

- Unit tests for argument encoding (golden ETF blobs per
  documented arg shape).
- Integration test against the mise-pinned OTP toolchain:
  spawn a named node via `mise exec -- erl -sname ...`,
  drive the wrapped BIF, assert the typed output matches
  what the static-side parser would have produced. The
  experiment shape from
  `~/projects/rizer/docs/crates/rizer-trace-live.md`
  *Notes on design choices* (exemplified by the
  `dbg-lifecycle-process-tracer.erl` /
  `dbg-lifecycle-ip-port-tracer.erl` fixtures in the
  trace-live oracle directory) is the canonical pattern.
- No new oracle file. Per ADR 0016: live crates compose
  oracle-backed parts (the static parser + the wire
  format); the lifecycle layer is exercised by the
  integration test, not by a committed oracle.
- Per-error-variant unit tests for the typed error enum.

**Trust model.** Same-access caveat from `trust-model.md`.
The remote node is one the consumer chose to connect to;
authentication is at the dist layer. RPC replies are
typed-error-mapped without panics. No defence against a
hostile peer.

## Out of scope, common to most live crates

These show up over and over. Naming them once here keeps
each scope doc shorter:

- **Async / tokio.** ADR 0002 deferral. Each crate may
  reference back here.
- **Salsa.** ADR 0003.
- **Logging.** Foundation rule -- live crates return
  data + errors, not log lines.
- **Multi-node fan-out.** Use `rizer-cluster` for membership;
  one live-crate-instance per node.
- **Embedded TLS.** The `-live` crate does not embed TLS
  machinery. TLS dist is supported by handing a
  `rizer_erldist_tls_blocking::TlsDistConnection` (an
  `Adapter` impl) to `with_adapter` per ADR 0024. The seam
  between transport choice and `-live` client is the
  `Adapter` trait at the sans-io tier, not a constructor
  flag.
- **Cookie reading from disk.** Cookie value flows through
  `connect()`'s `cookie: &str` parameter (matching
  `rizer-erldist-blocking::connect`); reading from disk is
  the consumer's job (or `rizer-cookie`).
- **Reconnection / backoff.** Same posture as
  `rizer-erldist-blocking`.
- **Active-mode TCP.** Passive reads + explicit polls.

Crate-specific out-of-scope still belongs in the crate's
scope doc. This list is the floor, not a ceiling.

## Two drivers exist; reconcile them before extracting a base

Each `-live` client today owns its transport and runs the
blocking drive loop (`rizer-rpc-blocking::drive`) over an
`Adapter` it holds -- the **standalone** driver, used by
`connect()` (Mode A). ADR 0025 added a second, **Node-bound**
driver: `rizer_node::NodePeerHandle`, an `Adapter` whose `poll`
split-routes inbound (RPC replies to the client, everything
else into the hosting Node), constructed by `Node::start_X`.
The `-live` clients reuse unchanged because both are just
`Adapter` impls.

The duplicated-RPC-client-pattern across the ~18 `-live` crates
(each with its own `DEFAULT_RPC_TIMEOUT`, client struct, drive
loop) is a known extraction target -- a shared standalone
`-live` RPC-client base (see `plan.md`). **Whoever designs that
base must reconcile it with `NodePeerHandle` first.** The open
question is whether there is *one* driver abstraction with two
impls (standalone owns a `DistConnection`; Node-bound borrows
the Node) or two parallel worlds. Extracting the standalone
base without considering the Node-bound driver risks a third
abstraction. The `RpcDriver`-trait shape ADR 0025 considered
and deferred (it rejected restructuring all 18 crates *just*
for the Node-bound split) is the natural place this resolves:
the shared-base extraction is the forcing function that earns
that trait, with the `NodePeerHandle` experience as input.

## BadRpc lifting: family-uniform top-level variant

Every `-live` crate whose codec emits a `BadRpc` variant exposes a
top-level `BadRpc { call: &'static str, reason: Box<Term> }` variant
on its own live error enum. The codec's `BadRpc` is NOT passed through
as `Codec(_::BadRpc { ... })`.

**Canonical shape** (`rizer-supervisor-live` is the reference):

```rust
#[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
BadRpc {
    call: &'static str,
    reason: Box<rizer_etf::Term>,
}
```

**Explicit `From<CodecError>` impl** (do NOT use `#[from]` when the
codec has `BadRpc` -- `#[from]` cannot lift a variant, it can only
tunnel the whole type):

```rust
impl From<CodecError> for XLiveError {
    fn from(e: CodecError) -> Self {
        match e {
            CodecError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}
```

**Consumer reason.** OTP's `rpc:call/4` wraps any remote crash or
nodedown failure in a `{badrpc, Reason}` envelope at the RPC tier,
independent of the BIF family. Consumers that want to implement
uniform retry logic across multiple `-live` families (e.g. "on
any `BadRpc { reason: nodedown }`, wait and retry") need a single
match arm, not one per-family nested path. Two levels of nesting
(`XLiveError::Codec(CodecError::BadRpc { ... })`) makes portable
retry logic across the family require three separate arms instead
of one.

**Which crates apply.** Only `-live` crates whose paired codec
already emits `BadRpc` need this treatment. Codecs that do not yet
have `BadRpc` detection are out of scope here; their `-live` wrapper
gets the lifted variant when the codec sweep adds `BadRpc` to the
codec. Codecs with no `BadRpc` (runtime-only queries that bypass
`rpc:call/4`, or crates where all calls go via a different channel)
have no `BadRpc` to lift.

**Crates that have lifted `BadRpc` top-level.** As of the sweep
that established this rule: `rizer-supervisor-live` (canonical
reference), `rizer-sys-live`, `rizer-app-runtime-live`,
`rizer-system-info-live`, `rizer-code-live`,
`rizer-global-live`, `rizer-pg-live`, `rizer-net-kernel-live`,
`rizer-persistent-term-live`, `rizer-process-info-live`,
`rizer-port-info-live`.

## What this doc is not

Not a template. A scope doc that boilerplates these
sections without adapting them to the crate is failing
ADR 0005. The shape exists so each scope doc can spend its
length on the crate's *unique* surface (recipe shape,
collection-result type, BIF semantics, error variants),
not on re-deriving the cross-cutting structure.

Not a relaxation of ADR 0005. Every live-family crate
still ships a scope doc; the scope doc still walks the
release-readiness checklist; status still flips to ready
only on completion. This stewardship note saves
re-derivation, not work.
