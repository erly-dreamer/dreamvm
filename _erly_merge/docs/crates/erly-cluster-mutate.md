# erly-cluster-mutate

Status: ready
Release: v0.1
Layer: 6 (see xtask layer map; depends on `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-erldist`; delegates to the
ready ADR-0017 codec siblings `erly-code`, `erly-supervisor`)

## What this crate is

The mutating sibling of `erly-cluster`. Where `erly-cluster` is
the typed BIF-wrapper toolkit for cluster introspection -- read-only
apart from the single node-wide `erlang:system_flag/2` setter it
inherits from the `erly-system-info` codec (see that crate's
Out-of-scope note) -- `erly-cluster-mutate` covers the verbs that
change remote-peer state: exit signals, process suspension, code
purge, application lifecycle, name registration, and per-process
flag writes.

The split from `erly-cluster` is a separation-of-concerns scope
cut, not a deferral. Tools reaching for a read-only introspection
toolkit should not have mutation primitives in the same surface;
mixing them creates a side-channel of trust ("I imported the
introspection crate, why is `exit/2` in scope"). A long-running
Rust-side service that needs to mutate cluster state -- a
deployment controller staging a rolling restart, a
partition-aware cache eviction service poking processes during
failover, a code-load-coordination service purging old module
versions in lockstep across peers -- reaches for this crate. Tools
that only read reach for `erly-cluster` and never see the
mutation surface.

Same sans-io shape as `erly-cluster`: each verb is a
`(PendingId, DistMessage, ReplyParser<T>)` triple. The caller
threads the `DistMessage` through whichever `erly-erldist`
adapter they have. A `MutateSession` ergonomics layer collapses
the (build, send, poll, parse) dance for the synchronous case.
No transport, no runtime, no state beyond what each `rpc:call`
carries.

References:

- `erts/preloaded/src/erlang.erl` -- `exit/2`, `exit/3`
  (signal-options form), `suspend_process/1,2`, `resume_process/1`,
  `process_flag/2` (self-flag form), `process_flag/3` (remote
  `save_calls` form), `register/2`, `unregister/1`.
- `lib/kernel/src/code.erl` -- `purge/1`, `soft_purge/1`
  (codec already in `erly-code`; delegated here).
- `lib/kernel/src/application.erl` -- `start/1,2`, `stop/1`,
  `ensure_started/1,2` (wire shape verified against that file).
- `lib/stdlib/src/supervisor.erl` -- `restart_child/2`,
  `terminate_child/2`, `delete_child/2`, `start_child/2`
  (codec already in `erly-supervisor`; delegated here).

## Resolved open questions

### 1. Full vs curated mutation surface

**Decision: CURATED, expanding on caller demand.**

The full documented mutating BIF surface across `erlang`, `code`,
`application`, and `supervisor` is wide. Shipping every last
verb upfront (e.g. `set_net_ticktime/1,2`, `erlang:system_flag`,
`global:re_register_name`, `code:load_binary`) would mix verbs
that serve fundamentally different tool profiles into a single
flat surface, making the crate feel shapeless.

The tool-builder test is the deciding criterion. The curated
set below covers the verbs a *cluster operations tool* (rolling
restart controller, process-level debugger, hot-code deploy
coordinator, partition-recovery service) reaches for against a
remote OTP peer. `set_net_ticktime` is the archetypal
diagnostic-mode verb that goes in a separate `erly-net-kernel-
mutate` crate when it earns one (see Deferred). `code:load_binary`
is HCR-safety territory (`erly-rollout`); it is out of domain
here. Verbs in-domain for this crate but not yet demanded by
any named profile land in Deferred with explicit engineering
reason.

The five submodules (`process`, `code`, `app`, `name`, `flag`)
map to the five clusters of concern a cluster-mutation tool
reaches for. Each submodule stays internally coherent. Adding
a sixth submodule later (e.g. `net_kernel_mutate` once
`set_net_ticktime` earns caller demand) does not break the
existing surface.

Justification against the simplicity discipline: three similar
verbs per submodule > premature merge; each submodule's concerns
are distinct enough to keep separate rather than flatten. The
five-submodule structure mirrors `erly-cluster` exactly, which
callers using both crates already know.

### 2. Process-flag enum split

**Decision: FLAT ENUM, typed per-variant payload, `FlagValue`
sum type gated by variant.**

OTP's `process_flag/2` (self-target) accepts 10 documented
flag atoms plus the deliberately-undocumented `monitor_nodes`
form (which uses `process_flag/2` under the hood but is a
`net_kernel` concern). The typed enum is flat; the variant's
associated value is typed per-flag.

The resource-vs-behaviour split the stub proposed would add
abstraction without a load-bearing reason pre-1.0. A caller
reaching for `ProcessFlag::Priority(PriorityLevel::High)` does
not benefit from it living in a `BehaviourFlag` sub-enum vs
sitting at the top level. If a post-v0.1 extension wave finds
the flat enum unwieldy (e.g. 30 variants), grouping earns its
place then.

The remote `process_flag/3` form (`Pid, save_calls, N`) is a
separate verb (`flag::set_save_calls(rpc, pid, n)`) because the
`/3` form is scoped to a single flag (`save_calls` only per
`erlang.erl:5517-5521`) and takes a `Pid` argument -- the
self-modifying `/2` shape is structurally different. Merging
them into a single `set_flag` entry point would require an
awkward enum that branches on whether a `Pid` is present.

Flags modelled at v0.1 (from `erlang.erl:8308-8343`, all
documented):

- `TrapExit(bool)` -- `trap_exit`
- `Priority(PriorityLevel)` -- `low | normal | high | max`
- `MinHeapSize(u64)` -- `min_heap_size`
- `MinBinVheapSize(u64)` -- `min_bin_vheap_size`
- `MaxHeapSize(MaxHeapSize)` -- the structured map form
- `MessageQueueData(MessageQueueData)` -- `off_heap | on_heap`
- `SaveCalls(u32)` -- `0..=10000` (`erlang.erl:8262`,`:8336`);
  self-target form only. Construct via
  `ProcessFlag::try_save_calls(n)` to validate the range locally;
  the bare variant remains constructible without validation and preserves
  the supplied non-negative integer for OTP to validate.
- `Sensitive(bool)` -- `sensitive`
- `FullsweepAfter(u32)` -- `fullsweep_after`
- `AsyncDist(bool)` -- `async_dist`

`ErrorHandler(Atom)` (the `error_handler` flag) is a known
in-domain gap -- see the Deferred section. The previous
framing ("misuse cascades") is inconsistent with `exit/2` and
`code:purge` shipping in the same crate; the flag needs to
join the enum before the surface is complete.

The `{monitor_nodes, _}` form of `process_flag` is out of
domain: it is `net_kernel`'s mechanism, not a general-purpose
process flag. `net_kernel:monitor_nodes/1,2` is the documented
API; the `process_flag` form is an implementation detail.

### 3. Application start type

**Decision: EXPOSE ALL THREE TYPES explicitly; no default hiding.**

OTP's `application:start/2` takes `Type :: restart_type()` which
is `permanent | transient | temporary` (`application.erl:74`).
`start/1` defaults to `temporary` (`application.erl:489-490`).

The typed surface exposes both forms:

```text
pub fn start(rpc: &mut Rpc, app: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>),...>;

pub fn start_typed(rpc: &mut Rpc, app: Atom, start_type: AppStartType)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>),...>;
```

`start` calls `application:start/1` (OTP default = `temporary`).
`start_typed` calls `application:start/2` with the explicit type.

Rationale: hiding the `Type` axis behind a single function would
force callers who want `permanent` or `transient` semantics to
know which underlying OTP function name to reach for. Exposing
both functions makes the contract explicit -- `start` is for
cases where the caller wants OTP's default behaviour; `start_typed`
is for cases where the caller has an opinion. The type names
follow OTP spelling: `Permanent`, `Transient`, `Temporary` as
variants of `AppStartType`.

OTP semantics documented per `application.erl:521-529`:

- `permanent`: application crash brings down the whole node.
- `transient`: abnormal termination brings down the node; normal
  exit is reported only.
- `temporary` (default): any termination is reported only.

`ensure_started(app)` / `ensure_started_typed(app, type)` are
also in scope -- these wrap `application:ensure_started/1,2` and
return `AppStartResult::AlreadyStarted` for already-started
applications. The same type-pair pattern applies.

### 4. Relationship to `erly-authorization`

**Decision: NO SEAM IN THIS CRATE; `erly-authorization` wraps
the session, not the verbs.**

`erly-authorization` is anticipated (roadmap, post-buildout),
but its scope doc does not exist yet and no caller has asked
for capability-tier gating. Baking an authorization seam into
`erly-cluster-mutate` now would be speculative API hardening
before we know the shape -- exactly the pre-1.0 pattern the
stewardship doc warns against.

The natural seam is the `MutateSession` layer: an
`AuthorizedMutateSession<A, P>` wrapper in a future
`erly-cluster-mutate-auth` crate (or as a `erly-authorization`
integration module) that gates per-verb calls through a policy.
The underlying `(PendingId, DistMessage, ReplyParser)` triple
functions and the `MutateSession` struct stay policy-free; the
authorization layer wraps from the outside.

This is the same "local complexity > global complexity" principle
that keeps `erly-cluster`'s `Session` policy-free: callers
that need gating add it at the composition boundary, not inside
the toolkit crate.

## Scope

Submodule structure mirrors `erly-cluster`, and so does the re-export
split: a type the root itself spells is re-exported at the root; a type
that belongs to one domain is re-exported by that domain's module and
named `module::Type` by the signatures that return it.

```rust
// Crate-wide -- root.
pub use erly_code::CodeError;
pub use erly_erldist::{Adapter, DistEvent, DistMessage, NodeDownReason};
pub use erly_etf::Term;
pub use erly_rpc::{PendingId, Rpc, SpawnNotNegotiated, Status};
pub use erly_supervisor::SupervisorError;
pub use erly_symbols::{Atom, AtomError, Pid};

// Domain-owned -- the module that deals in them.
// code::{PurgeResult, SoftPurgeResult},
// supervisor::{RestartChildOk, StartChildResult}
```

Each verb follows the same pattern as the read-only sibling:

```text
pub fn <verb>(
    rpc: &mut Rpc,
    args: <Args>,
) -> Result<(PendingId, DistMessage, ReplyParser<T>), MutateError>;
```

### `ReplyParser<T>`

The central return component for every verb. Step 4 of the
(build, send, poll, parse) dance: feed the received `Term`
reply through `parse` to get the typed result.

```text
pub struct ReplyParser<T> { /* ... */ }

impl<T> ReplyParser<T> {
    pub fn parse(self, reply: erly_etf::Term) -> Result<T, ReplyParseError>;
}
```

`is_badrpc` detection runs before the success-shape
pattern-match inside every `parse` call (per the AGENTS.md
pitfall). Callers building their own (build, send, poll)
loop feed the polled `Term` here; `MutateSession` calls
`parse` internally after polling.

### `process` submodule

```text
pub struct ExitOpts {
    /// Send the signal as a priority exit signal (OTP 28+).
    /// OTP encodes this as the bare `priority` option atom.
    pub priority: bool,
}

pub enum Asynchronous {
    /// Plain `asynchronous` atom.
    Bare,
    /// `{asynchronous, ReplyTag}` tuple (`Opt :: {asynchronous,
    /// term()}` per `erlang.erl:6361`). The eventual `{ReplyTag,
    /// State}` reply lands in the *calling* process's mailbox
    /// (rex when driven via `rpc:call/4`).
    WithReplyTag(Term),
}

pub struct SuspendOpts {
    /// Asynchronous-suspend selector (`asynchronous` atom or
    /// `{asynchronous, term()}` tuple; `erlang.erl:6367-6378`).
    /// `None` is the synchronous form (caller blocks until
    /// `Suspendee` has suspended).
    pub asynchronous: Option<Asynchronous>,
    /// Do not increment the suspend count if the calling process is
    /// already suspending the target (`unless_suspending`;
    /// `erlang.erl:6378`). Causes the BIF to return `false`.
    pub unless_suspending: bool,
}

pub enum SuspendResult {
    /// `true` -- the suspend count on `Suspendee` was incremented.
    Suspended,
    /// `false` -- no change to the suspend count (only reachable
    /// with `unless_suspending` set; `erlang.erl:6334-6336`).
    AlreadySuspending,
}
```

```text
pub fn exit(rpc: &mut Rpc, pid: Pid, reason: Term)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;

pub fn exit_opts(rpc: &mut Rpc, pid: Pid, reason: Term, opts: ExitOpts)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;

pub fn suspend(rpc: &mut Rpc, pid: Pid)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;

pub fn suspend_opts(rpc: &mut Rpc, pid: Pid, opts: SuspendOpts)
    -> Result<(PendingId, DistMessage, ReplyParser<SuspendResult>), MutateError>;

pub fn resume(rpc: &mut Rpc, pid: Pid)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;
```

`exit` wraps `erlang:exit/2`. Reply is always `true` on OTP's
side when the call completes (the signal is sent; delivery is
asynchronous). The parser surfaces `BadRpc` for the `{badrpc,
_}` envelope; there is no typed-error return from OTP on this
verb.

`exit_opts` wraps `erlang:exit/3` (the signal-options form
added in OTP 28; `erlang.erl:2647`, `-doc #{since => <<"OTP
28.0">>}`). `ExitOpts` mirrors OTP's option list: currently
`priority` only. The two-arg and three-arg forms are separate
functions because `exit_opts` is OTP-28+ and callers operating
against older peers need to know which form to use.

`suspend` wraps `erlang:suspend_process/1` whose spec is `'true'`
(`erlang.erl:6386`). `suspend_opts` wraps
`erlang:suspend_process/2` (spec `boolean()`; `erlang.erl:6361`)
with the `asynchronous` / `{asynchronous, term()}`,
and `unless_suspending` option forms
(`erlang.erl:6367-6390`). Reply: `SuspendResult::Suspended`
(`true`) or `SuspendResult::AlreadySuspending` (`false`, only
reachable with `unless_suspending`). `NoSuchProcess` surfaces
when OTP raises `badarg`.

`resume` wraps `erlang:resume_process/1`. Reply: `true`.

### `code` submodule

```text
pub fn purge(rpc: &mut Rpc, module: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<PurgeResult>), MutateError>;

pub fn soft_purge(rpc: &mut Rpc, module: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<SoftPurgeResult>), MutateError>;
```

Both functions delegate their wire encoding and reply decoding
to `erly-code` (the ready layer-4 ADR-0017 codec). Types
`PurgeResult` and `SoftPurgeResult` are `pub use
erly_code::PurgeResult` and `pub use erly_code::SoftPurgeResult`.

`purge` kills processes still running old code. `soft_purge`
declines and returns `BlockedByProcess` if any process is
still running the old code. The HCR-safety / hot-code-reload
lattice is out of domain here; this crate exposes the primitives,
safety analysis is a higher-tier caller's concern.

### `app` submodule

```text
pub fn start(rpc: &mut Rpc, app: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError>;

pub fn start_typed(rpc: &mut Rpc, app: Atom, start_type: AppStartType)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError>;

pub fn ensure_started(rpc: &mut Rpc, app: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError>;

pub fn ensure_started_typed(rpc: &mut Rpc, app: Atom, start_type: AppStartType)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError>;

pub fn stop(rpc: &mut Rpc, app: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<AppStopResult>), MutateError>;
```

`AppStartType` is `Permanent | Transient | Temporary` per OTP's
`restart_type()` type (`application.erl:74`). See Q3 resolution
above for the semantic differences between the three types.

`AppStartResult` is `Started`, `AlreadyStarted`,
`NotStarted { dep: Atom }` (missing required dependency),
`BadApplication`, or `OtherError(Term)` for unclassified OTP
errors.

`AppStopResult` mirrors the `{ok} | {error, Reason}` shape from
`application:stop/1`. `NotStarted` is the primary error.

**Boundary note:** `erly-app-control` (layer-8, host tier) owns
the *local* application-controller logic for a Rust-side BEAM
node. This submodule owns the *remote* RPC path to an existing
OTP peer's application controller. The two crates do not overlap:
`erly-app-control` hosts the controller; `erly-cluster-mutate`
calls into a peer's existing controller.

### `name` submodule

```text
pub fn register(rpc: &mut Rpc, name: Atom, pid: Pid)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;

pub fn unregister(rpc: &mut Rpc, name: Atom)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;
```

Both wrap `erlang:register/2` and `erlang:unregister/1`
respectively. OTP returns `true` on success and raises `badarg`
on failure (name already registered, pid not alive, name is an
atom reserved by the system). The parsers surface:
`ReplyParseError::BadArg` for all three cases because OTP's
`badarg` exception does not distinguish them.

`global` and `pg` registries are separate codec families
(`erly-global` ships the read side; the mutation BIFs
`re_register_name/3`, `unregister_name/1` belong in that codec
per the BIF-completeness rule, not in a sibling crate). This
submodule is the local `erlang:register/2` surface only.

### `flag` submodule

```text
pub fn set_flag(rpc: &mut Rpc, flag: ProcessFlag)
    -> Result<(PendingId, DistMessage, ReplyParser<ProcessFlag>), MutateError>;

pub fn set_save_calls(rpc: &mut Rpc, pid: Pid, n: u32)
    -> Result<(PendingId, DistMessage, ReplyParser<u32>), MutateError>;
```

`set_flag` wraps `erlang:process_flag/2` (the self-targeting
form -- it sets the flag on the calling process, which is `rex`
when the call is routed via `rpc:call/4`). `set_flag` takes no
`Pid` argument because `/2` has no per-pid targeting; the RPC
routes to the peer node, the flag affects `rex` on that node.
The reply is the previous value of the flag, typed as
`ProcessFlag`. OTP raises `badarg` on an unknown flag or bad
value; the parser surfaces `MutateError::BadArg`. For per-pid
flag setting use [`set_save_calls`] which wraps the `/3` form
(`save_calls` only).

`set_save_calls` wraps `erlang:process_flag/3` (the only `/3`
form; `erlang.erl:5517-5521`: `Pid, save_calls, N`). The reply
is the previous `save_calls` value as `u32`.

`ProcessFlag` is a flat enum (see Q2 resolution above):

```text
pub enum ProcessFlag {
    TrapExit(bool),
    Priority(PriorityLevel),
    MinHeapSize(u64),
    MinBinVheapSize(u64),
    MaxHeapSize(MaxHeapSizeOpts),
    MessageQueueData(MessageQueueData),
    SaveCalls(u32),
    Sensitive(bool),
    FullsweepAfter(u32),
    AsyncDist(bool),
}

pub enum PriorityLevel { Low, Normal, High, Max }
pub enum MessageQueueData { OffHeap, OnHeap }

pub struct MaxHeapSizeOpts {
    pub size: u64,
    pub kill: Option<bool>,
    pub error_logger: Option<bool>,
    pub include_shared_binaries: Option<bool>,
}
```

`PriorityLevel::Max` is modelled because OTP documents it (the
type spec includes it), even though OTP notes it is reserved for
internal use. Callers that set `max` priority on a remote process
own that decision.

### `supervisor` submodule

```text
pub fn start_child(rpc: &mut Rpc, sup: SupervisorRef, spec_or_args: Term)
    -> Result<(PendingId, DistMessage, ReplyParser<StartChildResult>), MutateError>;

pub fn restart_child(rpc: &mut Rpc, sup: SupervisorRef, id: Term)
    -> Result<(PendingId, DistMessage, ReplyParser<RestartChildOk>), MutateError>;

pub fn terminate_child(rpc: &mut Rpc, sup: SupervisorRef, id: Term)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;

pub fn delete_child(rpc: &mut Rpc, sup: SupervisorRef, id: Term)
    -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError>;
```

All four delegate their wire encoding and reply decoding to
`erly-supervisor` (the ready layer-4 ADR-0017 codec).

`SupervisorRef` is **locally defined** in `erly-cluster-mutate`:

```text
pub enum SupervisorRef {
    Pid(Pid),
    Name(Atom),
}
```

It accepts both a `Pid` and a local registered `Name`, which is
the shape mutation callers need (you might restart a child of
a supervisor you know only by name). `erly-supervisor`'s own
`SupervisorRef` has a different shape; this crate's version is
purpose-built for the RPC call site.

`StartChildResult` and `RestartChildOk` are re-exported from
`erly-supervisor`:

```text
pub use erly_supervisor::{StartChildResult, RestartChildOk};
```

`ChildId` is `Term` (same as `erly-supervisor`'s encoding;
any term can be a child id).

`start_child` is included because a deployment controller that
dynamically manages a `simple_one_for_one` supervisor must be
able to add children. It pairs with `terminate_child` and
`delete_child` for cleanup.

The read side (`which_children`, `count_children`, `get_childspec`)
stays in `erly-cluster`. This submodule is the mutation surface
only.

### `MutateSession` ergonomics layer

```text
pub struct MutateSession<'a, A> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
}

pub use erly_erldist::Adapter;

impl<'a, A: Adapter> MutateSession<'a, A> {
    pub fn new(rpc: &'a mut Rpc, adapter: &'a mut A) -> Self;

    // process submodule methods
    pub fn exit(&mut self, pid: Pid, reason: Term, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
    pub fn exit_opts(&mut self, pid: Pid, reason: Term,
                     opts: process::ExitOpts, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
    pub fn suspend(&mut self, pid: Pid, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
    pub fn suspend_opts(&mut self, pid: Pid, opts: process::SuspendOpts,
                        timeout: Duration)
        -> Result<process::SuspendResult, SessionError<A::Error>>;
    pub fn resume(&mut self, pid: Pid, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;

    // code submodule methods
    pub fn purge(&mut self, module: Atom, timeout: Duration)
        -> Result<code::PurgeResult, SessionError<A::Error>>;
    pub fn soft_purge(&mut self, module: Atom, timeout: Duration)
        -> Result<code::SoftPurgeResult, SessionError<A::Error>>;

    // app submodule methods
    pub fn start_app(&mut self, app: Atom, timeout: Duration)
        -> Result<app::AppStartResult, SessionError<A::Error>>;
    pub fn start_app_typed(&mut self, app: Atom, start_type: app::AppStartType,
                           timeout: Duration)
        -> Result<app::AppStartResult, SessionError<A::Error>>;
    pub fn ensure_started_app(&mut self, app: Atom, timeout: Duration)
        -> Result<app::AppStartResult, SessionError<A::Error>>;
    pub fn ensure_started_app_typed(&mut self, app: Atom,
                                    start_type: app::AppStartType,
                                    timeout: Duration)
        -> Result<app::AppStartResult, SessionError<A::Error>>;
    pub fn stop_app(&mut self, app: Atom, timeout: Duration)
        -> Result<app::AppStopResult, SessionError<A::Error>>;

    // name submodule methods
    pub fn register(&mut self, name: Atom, pid: Pid, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
    pub fn unregister(&mut self, name: Atom, timeout: Duration)
        -> Result<(), SessionError<A::Error>>;

    // flag submodule methods
    pub fn set_flag(&mut self, flag: flag::ProcessFlag, timeout: Duration)
        -> Result<flag::ProcessFlag, SessionError<A::Error>>;
    pub fn set_save_calls(&mut self, pid: Pid, n: u32, timeout: Duration)
        -> Result<u32, SessionError<A::Error>>;

    // supervisor submodule methods
    pub fn start_child(&mut self, sup: supervisor::SupervisorRef,
                       spec_or_args: Term,
                       timeout: Duration)
        -> Result<supervisor::StartChildResult, SessionError<A::Error>>;
    pub fn restart_child(&mut self, sup: supervisor::SupervisorRef, id: Term,
                         timeout: Duration)
        -> Result<supervisor::RestartChildOk, SessionError<A::Error>>;
    pub fn terminate_child(&mut self, sup: supervisor::SupervisorRef, id: Term,
                           timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
    pub fn delete_child(&mut self, sup: supervisor::SupervisorRef, id: Term,
                        timeout: Duration)
        -> Result<(), SessionError<A::Error>>;
}
```

`MutateSession` follows the same (build, send, poll, parse)
collapse as `erly-cluster::Session`. Callers using both
`erly-cluster::Session` and `MutateSession` against the same
connection build separate session objects over the shared
`rpc` and `adapter`.

The `Adapter` trait is re-exported from `erly-erldist`
(identical to the re-export in `erly-cluster`). No new I/O
surface.

### Error types

```text
pub enum MutateError {
    InvalidArgument { reason: &'static str },
    // `SpawnNotNegotiated` is re-exported at the crate root so callers
    // matching this variant need not add `erly-rpc` as a direct dep.
    Encode(erly_rpc::SpawnNotNegotiated),
}

pub enum SessionError<E> {
    Mutate(MutateError),
    Adapter(E),
    Timeout,
    BadReply { reason: ReplyParseError },
    BadRpc(Term),
    NodeDown { reason: Option<NodeDownReason> },
}

pub enum ReplyParseError {
    UnexpectedShape { context: &'static str, got: TermDescription },
    BadAtomConstruction { source: erly_symbols::AtomError },
    NoSuchProcess { call: &'static str },
    BadArg { call: &'static str, reason: TermDescription },
    BadRpc { call: &'static str, reason: Box<Term> },
    /// Typed source from the delegated `erly-code` codec (purge,
    /// soft_purge); preserves the codec's diagnostic context per
    /// ADR 0017 / AGENTS.md "stringifying a typed error" pitfall.
    CodeCodec(erly_code::CodeError),
    /// Typed source from the delegated `erly-supervisor` codec;
    /// preserves the codec's diagnostic context.
    SupervisorCodec(erly_supervisor::SupervisorError),
}
```

`ReplyParseError` and `SessionError` are `Debug` only (not
`Clone` / `PartialEq`): the two delegated-codec variants carry
typed sources from `erly-code` and `erly-supervisor` which are
`Debug`-only by design (thiserror-derived error enums per ADR
0017). Callers needing structural compare on this crate's
errors do so on a per-variant projection.

`TermDescription` is `pub use erly_etf::TermDescription` (the
canonical type per the AGENTS.md pitfall; no local copy).

`NodeDownReason` mirrors the ADR-0026 payload (`ConnectionClosed
| NetTickTimeout | SendNetTickFailed`); re-exported from
`erly-erldist` where it lives.

## Out of scope

### Out of domain

- **Read-only introspection.** `erly-cluster` owns that.
- **Arbitrary code loading.** `code:load_binary/3`,
  `code:load_file/1` inject new code into the peer's code
  path. This is HCR-safety territory (`erly-rollout`). The
  mutation primitives here operate on modules already in the
  peer's code path; loading a module into the peer is a
  different concern with its own safety analysis.
- **Distributed locks / multi-peer coordination.** Mutating
  cluster state safely across N peers requires coordination
  (consensus, leases, fencing tokens). This crate provides
  single-peer primitives; multi-peer fan-out with caller-
  supplied coordination lives in `erly-cluster-fanout`.
- **`net_kernel` mutation verbs** (`set_net_ticktime/1,2`,
  `connect_node/1`, `disconnect_node/1`, `monitor_nodes/1,2`).
  These operate on the distribution layer, not on application
  or process state. `erly-net-kernel` (the read-side codec) is
  the right home for the mutation verbs per the BIF-completeness
  rule; they share the same codec shape as the read verbs that
  already live there.
- **`global` and `pg` registry mutations.**
  `global:re_register_name/3`, `global:unregister_name/1`,
  `pg:join/2,3`, `pg:leave/2,3`. These belong in their
  respective codecs (`erly-global`, `erly-pg`) per the BIF-
  completeness rule: the mutation verbs share the same codec
  shape as the read verbs that already ship there. This crate
  composes codecs; it does not own them.
- **`erlang:system_flag/2`.** Mutates node-wide settings
  (scheduler count, allocation strategy, max processes, etc.).
  Out of domain: the blast radius is the whole node, not a
  process or application. Already shipped in `erly-system-info`
  (the layer-4 codec that owns both `system_info/1` and
  `system_flag/2`); callers reaching for node-wide flags
  reach for that crate.
- **Application lifecycle on a Rust-side host node.**
  `erly-app-control` (layer 8, anticipated) owns the local
  application-controller logic. This crate's `app` submodule
  covers remote RPC calls to a real OTP peer's controller.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  Callers pick their adapter.

### Deferred (with engineering reason)

- **`process_flag(error_handler, module())`.** In domain (it is
  a documented `process_flag/2` variant; `erlang.erl:8076-8082`).
  This is a known gap: the other nine documented flags ship;
  `error_handler` is omitted. The previous deferral reasoning
  ("misuse cascades across the node") is inconsistent with this
  crate shipping `exit/2` (kills any process), `code:purge`
  (kills processes running old code), and `application:stop`
  (takes down subtrees) -- all of which have equal or greater
  blast radius. The trust-model section is explicit that the
  caller owns the authorization decision; the same applies
  here. Per the tool-builder test, a cluster operations tool
  that reaches for the documented process-flag surface expects
  all ten flags, not nine. **Status:** the `ProcessFlag` enum
  needs an `ErrorHandler(Atom)` variant and matching encode /
  decode paths. Ships when the gap is closed; the deferral is
  acknowledged as incompleteness, not a principled cut.
- **`exit_opts` OTP-28+ guard.** The `erlang:exit/3` form was
  added in OTP 28 (`erlang.erl:2647`, `-doc #{since =>
  <<"OTP 28.0">>}`). `exit_opts` ships in v0.1 but callers on
  older peers get a `BadRpc` at runtime (the BIF is undefined
  there). A compile-time version gate or a `try_exit_opts` that
  issues the `/2` form as a fallback earns its place when a
  caller that needs cross-version compatibility surfaces.
  Engineering reason: OTP version gating at the codec tier
  requires plumbing the target OTP version through as a
  parameter; that is a workspace-wide design question not yet
  resolved. **Trigger:** cross-version caller appears.
- **Async-adapter bridge (`erly-cluster-mutate-tokio`-style).**
  The `Adapter` trait makes async adapters straightforward, and
  `erly-erldist-tokio` (Status: ready) provides the async
  adapter shape. Engineering reason: the
  `erly-cluster-mutate-tokio` sibling is queued as the tokio
  half of the capability triplet per ADR 0029, alongside the
  other `-tokio` siblings still pending scope docs. The bridge
  is mechanical wiring (no design questions outstanding), so it
  lands when the next `-tokio` capability sweep is scheduled.
  **Trigger:** the next `-tokio` capability sweep, or a
  caller that drives cluster mutation from a tokio runtime,
  whichever lands first.
- **`erly-authorization` capability-tier gating.** See Q4
  resolution above. Engineering reason: `erly-authorization`
  does not have a scope doc; co-designing the seam before the
  outer crate exists would bake speculative API into a
  foundation-tier crate. **Trigger:** `erly-authorization` scope
  doc is finalized and the `AuthorizedMutateSession` wrapper
  is designed at the composition boundary.

## Behavioural guarantees

- Every function is a pure builder: it constructs the
  `DistMessage` and returns the `ReplyParser`; no side effects
  on the local process, no I/O.
- The `ReplyParser` is total over the v0.1 OTP documented
  reply shapes for each verb: every documented return value
  decodes (including the `boolean()` `false` arm of
  `suspend_process/2` and the structured-map form of the
  `max_heap_size` flag old-value reply); unexpected shapes
  return `ReplyParseError` with a precise `context` string and
  a `TermDescription`. Delegated codec failures (`code`,
  `supervisor`) surface as typed `CodeCodec` / `SupervisorCodec`
  variants chaining via `source()` so the codec's diagnostic
  context is preserved.
- `is_badrpc` detection runs on every `parse_*_reply` before
  pattern-matching on the success shape (per the AGENTS.md
  pitfall; canonical idiom from `erly-supervisor`).
- No `panic!` on user input; no `unwrap` outside tests.
- `Send + Sync + 'static` on all public types.

## Trust model

Cookie-authenticated peer at the dist layer, same as
`erly-cluster`. Mutation operations have higher blast radius than
introspection (`exit/2` can kill a process; `application:stop`
can take down a subtree; `code:purge` kills processes running old
code), but the trust-tier discipline does not change: the caller
owns the authorization decision.

A caller that needs capability-based gating between "read this
cluster" and "mutate this cluster" adds that at the session
composition layer; see Q4 resolution and the Deferred entry for
`erly-authorization`.

Same-access caveat per `stewardship/trust-model.md`: a user
attacking themselves (their own cookie, their own configured peer)
is out of scope.

## Performance budget

- Workload: sparse. Mutation operations are inherently one-shot
  (you do not poll `exit/2` in a loop). Per-session call count
  is low: a rolling-restart controller issues at most O(N)
  operations for N processes or applications.
- Budget: per-call overhead dominated by the RPC round trip.
  The crate's own work (term construction, term destructuring)
  is microseconds; "don't be embarrassing" is the bar.
- Reply parsers that preserve an unclassified owned payload move
  that payload into the typed result rather than deep-cloning its
  term tree.
- Benchmarks: not earned. If a workload surfaces that is latency-
  sensitive (e.g. coordinating a large-scale purge across many
  modules in rapid succession), reconsider.

## Test discipline

- **Unit tests** per submodule, per verb: hand-construct the
  reply `Term` OTP emits, feed through the parser, assert the
  typed result. Per `ReplyParseError` variant: hand-construct
  a malformed or error reply, assert the specific error.
  `is_badrpc` detection tested with a synthetic `{badrpc, _}`
  term per verb.
- **Session-layer tests** (`tests/session.rs`). Exercises
  `MutateSession` against `MockAdapter` (from
  `erly_otp_harness::mock`, the canonical shared mock per the
  AGENTS.md pitfall). Coverage: smoke-path for each submodule;
  one test per `SessionError` variant.
- **Real-OTP integration test** (`tests/realotp.rs`). Self-skips
  via `OtpFixture::start` returning `None` when `epmd`/`erl` are
  absent (self-skip discipline, not `#[ignore]`-gating, per
  project discipline). Spins up `epmd` + an OTP node, performs
  every v0.1 mutating verb against it, asserts post-mutation
  state via a follow-up `erly-cluster` introspection call
  (e.g. `exit(pid, kill)` followed by `process::is_alive(pid)`
  returning `false`; `soft_purge(module)` followed by
  `code::module_status` returning `not_loaded`). The mutate +
  read pairing is the natural integration shape; `erly-cluster`
  is a dev-dependency for the integration test.
- **Differential oracle** (`tests/fixtures/cluster_mutate_oracle.toml`,
  regenerated by `cargo xtask gen-cluster-mutate-oracle`).
  Covers 15 scenarios for the inline verb reply parsers (`exit`,
  `process_flag`, `suspend_process`, `resume_process`, `register`,
  `unregister`, `application:start`, `application:stop`). The `code`
  and `supervisor` delegation paths inherit oracle coverage from
  `erly-code` and `erly-supervisor` (ADR-0017 codec siblings). ADR 0016
  (adapter-crate carve-out) does not apply: `erly-cluster-mutate` is a
  layer-6 composition crate that owns its own inline reply parsing, not
  a byte-threading adapter.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers. `Send + Sync +
'static`. Std-only at the public surface plus `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-erldist` (for `Adapter`,
`DistMessage`, `DistEvent`, `NodeDownReason`), `erly-code`
(delegated codec for `purge`/`soft_purge`), and `erly-supervisor`
(delegated codec for the supervisor mutation verbs).

The canonical `impl Adapter for DistConnection` lives in
`erly-erldist-blocking`; callers wanting that wiring add it
as their own dep. This crate stays runtime-agnostic.

## Definition of done

- The six submodules (`process`, `code`, `app`, `name`, `flag`,
  `supervisor`) implemented per the public surface above.
  No `unsafe`, no `panic!` on user input, no `unwrap` outside
  tests.
- `MutateSession` ergonomics layer re-exports `Adapter` from
  `erly-erldist`; all session methods collapse the
  (build, send, poll, parse) dance correctly.
- `erly-code` and `erly-supervisor` types re-exported at the
  correct submodule paths; no local duplicates.
- Reply parsers total over the v0.1 OTP surface; every
  documented reply shape decodes; unexpected shapes return
  `ReplyParseError` with a precise `context`. `is_badrpc`
  detection on every `parse_*_reply`.
- Real-OTP integration test at `crates/erly-cluster-mutate/
  tests/realotp.rs`: self-skips when `epmd`/`erl` absent; runs
  by default otherwise. Every v0.1 verb exercised; post-mutation
  state verified via `erly-cluster` introspection.
- Unit tests: every parser happy path; every `ReplyParseError`
  variant; every `MutateError` variant. Session tests against
  `MockAdapter`: every `SessionError` variant pinned.
- Layer 6 entry in `crates/xtask/src/main.rs::layer_map`.
  All five preflight gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Open questions

None. All four stub open questions resolved above.
