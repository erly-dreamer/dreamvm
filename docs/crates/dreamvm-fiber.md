# dreamvm-fiber

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-fiber` runs blocking-style Rust process bodies on VM-owned coroutine
stacks. A fiber has a normal BEAM pid and mailbox, but waiting parks the
coroutine rather than an operating-system thread.

Most developers use this crate through `dreamvm-native`:

```rust,ignore
use dreamvm_native::prelude::*;
use dreamvm_native::process::SpawnError;

async fn start_worker(node: &Node) -> Result<ProcessHandle, SpawnError> {
    let spec = ProcessSpec::fiber(|fiber| {
        loop {
            match fiber.recv::<Command>() {
                Delivery::Info(Command::Stop) => return Ok(()),
                Delivery::Foreign(_) => continue,
                _ => {}
            }
        }
    }).registered("worker".parse().unwrap());

    node.spawn_process(spec).await
}
```

The fiber tier is experimental. Its safety and process semantics are covered,
but parts of the effect surface and idle scheduling still need work before the
experimental label can be removed.

## Process model

A fiber process enters through the synthetic `dreamvm_fiber:boot/1` module. Its
bootstrap BIF retrieves a pending `FiberFuture` from a one-shot registry and
returns that future through the scheduler's normal trap path. The process then
stays `TrapWaiting` while its coroutine is alive. Completion returns through
the ordinary bytecode `Return` path, so normal and abnormal exits use the same
process teardown as BEAM code.

In the ordinary runtime, the hidden bootstrap is a canonical
`NativeCall`/`BifArgs` registration. Direct and pending-child startup each
install the one-shot scalar token while holding the exact unpublished or
resident process heap scope, then publish only the complete interpreter task.
The BIF reads that token lexically and transfers the already-owned future into
the trap holder. It does not construct or project a legacy `Term`, and a token
that is rejected before task publication is reclaimed from the one-shot
registry.

Fiber-facing pids and references are provenance-preserving `dreamvm-term`
identities. `self_pid`, send/call destinations, monitor references, and
scatter/gather results keep that identity through a suspension; canonical
`erly-symbols` values are projections used only at resident and
distribution boundaries.

The scheduler installs a small per-poll channel before polling a fiber. A
suspending method records what it needs, yields the coroutine, and lets the
scheduler apply that request while it owns `ProcessState` and the resident
Store. On the next poll, the scheduler supplies the result and the method
continues. The coroutine never holds a borrowed `Process` or scheduler
reference across a suspension.

In the ordinary runtime, the coroutine's host-facing body
result is already a `TrapCompletion`. `FiberFuture` returns that completion
directly instead of projecting it through `Term` or `Exception`. Normal and
bounded Rust-panic completions use small rootless recipes. A selected
`ProcessSpec::fiber` error uses a private recipe that retains the exact
semantic exit source until the scheduler owns the parked destination. No
selected recipe retains a `Term`, `OffHeapTerm`, execution word, or resident
borrow. Cancellation drops the still-owned future or recipe, and a successful
recipe uses exactly one destination terminal. A malformed raw coroutine yield without a
park desire retires its pending future and uses that same rootless native-fault
recipe. It reports the bounded `{rust_panic, Message}` reason through ordinary
process teardown rather than an installation-failure reason.

Mailbox waits use two paths:

- `recv`, `try_recv`, and `recv_timeout` consume the first mailbox message.
- `recv_refs` and call replies use the scheduler's selective reference wait.

Messages delivered to the body are detached values. This keeps a suspended
coroutine from retaining a borrow into a process heap that may move or collect.
Fiber processes also use off-heap message queues for the same ownership reason.

In the ordinary runtime, a resumed message is one canonical
`OwnedTerm`. The fiber advances one bounded messaging decode session and yields
`Desire::DecodeYield` between work slices without rereading or rebuilding the
source. A typed mismatch stays `Delivery::Foreign`; projection or storage
refusal returns `Delivery::DecodeRejected` with the complete source and codec
cause, then the fiber can receive again. Outgoing send, call, timer, eval,
import, and exit desires retain only
same-thread `EncodeRecipe` values. The scheduler installs those recipes
under the sender's exact term scope and routes the resulting owner through the
common transaction. Eval and import returns arrive as `OwnedTerm`; raises keep
their typed class plus owned reason and stacktrace. No selected desire or
resume field retains a `Term`, `OffHeapTerm`, `TermRef`, execution word, or
resident borrow.

The selected `pg_monitor` path first receives a scheduler acknowledgement that
the resident PG mask is armed. It then sends the OTP subscription through the
same local-name gen-call transaction and decodes the snapshot from one owned
reply. Later membership deltas use the same bounded delivery decoder and select
their group value as a same-backing child owner. No PG-specific mailbox or
message authority exists beside the process mailbox.

The managed PG host accepts these local `'$gen_call'` subscription and
unsubscription forms (`{subscribe, scope}`, `{subscribe, {group, Group}}`, and
`{unsubscribe, Ref}`) from a live resident caller and removes the subscription
automatically when that caller exits. A foreign or already-retired caller cannot
create a managed subscription; when a reply route is still available, the
adapter returns its host error.

## Process-owned application producer

`Fiber::apply` and `apply_caught` record the same detached target and argument
vocabulary as external native homes, then cooperatively suspend. The fun
counterparts use the same request with an owned fun target. `Resume::ApplyResult`
returns the common detached result after the scheduler restores the actual
original boot task and coroutine. This producer grants no heap borrow, callable
resolver or alternate acknowledgement authority. Isolated `eval` is unchanged.

The scheduler retains complete roots for the actual parked boot bank and
restores it before resuming the original coroutine. Applied BEAM uses ordinary
trap routing, while migration remains excluded and poll and drop stay on the
original thread. Native-only application returns Unavailable without creating
placeholder BEAM execution. Retained boot-task storage and Fiber population
cost remain unqualified.

The BEAM-enabled boot task starts with sixteen execution words of X storage;
Y, call and catch stacks start empty. It retains ordinary interpreter state,
including inline optional operation holders, plus preadmitted materialization
and terminal-cleanup storage. These costs exceed the register allocation. The
original task and coroutine move into the apply parent without copying their
banks, then return before resumption. Native-only Fiber has no BEAM task.

The synthetic bootstrap still uses ordinary trace, exception and terminal
handling. Its short instruction sequence does not prove those admitted
operation holders unnecessary. Removing retained storage requires a complete
producer and cleanup cut with the existing root, refusal and thread-affinity
contracts; a Fiber-specific admission exemption is not that proof.

## Allocation lifetime

The bounded default-stack cache uses inline thread-local metadata. It retains
only empty coroutine stack mappings, with no heap container or VM identity.
The one-shot pending-fiber table releases its backing when its last handoff is
consumed or cancelled. A live scheduler thread therefore does not retain the
retired VM's allocation charges through these containers.

## Body API

`Fiber` currently provides:

- `recv`, `try_recv`, `recv_timeout`, and `recv_refs`;
- `sleep`;
- `apply`, `apply_caught`, `apply_fun`, and `apply_fun_caught` through the
  coordinated process-owned application consumer;
- a cached `self_pid` query;
- fire-and-forget `send` to local or remote pids, local registered names, and
  local or remote `{Name, Node}`, `global`, and `via` destinations;
- local and distributed pid `link`, `unlink`, `monitor`, and `demonitor`
  lifecycle effects;
- direct pid `exit` with an arbitrary BEAM reason;
- `start_timer`, `send_after`, `start_timer_at`, `send_after_at`,
  `read_timer`, and `cancel_timer` for local one-shot timers, plus
  `monotonic_time_ms` for the clock the absolute forms take their deadlines
  on;
- typed `call` to local or remote pids, local names, and local or remote
  `{Name, Node}`, `global`, and `via` destinations;
- typed `multi_call` to local or remote pids;
- `monitor_nodes`, with typed node-up and node-down deliveries;
- `trap_signal`, with typed OS-signal deliveries on a BEAM-capable runtime;
- crash-isolated `eval` and `eval_terms` with a finite deadline, plus `*_mfa`
  forms for a reusable canonical target;
- generated typed BEAM imports through each import's `_fiber` wrapper;
- `pg_monitor`, including typed membership updates through `Delivery`.

Finite waits accept `std::time::Duration` directly. `Timeout::infinity()` is
the explicit unbounded form. The fiber boundary rounds nonzero fractional
milliseconds up before handing them to the scheduler, so a timeout or sleep
never fires earlier than the Rust duration requested. A request duration beyond
the monotonic clock's range returns `CallError::DeadlineOutOfRange`. Other
finite waits saturate at the scheduler's latest deadline rather than wrapping
into an immediate timeout.

The `_at` timer forms take an absolute deadline instead, in the milliseconds
`monotonic_time_ms` reports. That is the same clock and unit as
`erlang:monotonic_time(millisecond)`, so they are the fiber's `{abs, true}`
option to `erlang:start_timer/4` and `erlang:send_after/4`. A periodic body
re-arming `deadline += period` therefore does not accumulate the drift a fresh
`now + period` collects on each iteration. A deadline already in the past fires
at the next expiry sweep, as OTP's absolute timers do. `monotonic_time_ms`
follows a test VM's virtual clock and does not park the fiber. The `{async,
Bool}` and `{info, Bool}` options of those BIFs have no fiber counterpart:
they choose whether a cancel or read result arrives as a message instead of a
return value, and the fiber's `cancel_timer` and `read_timer` park the
coroutine and return the value directly.

Timer references are minted by the owning scheduler's wheel rather than by the
fiber, so each one carries the arming scheduler in the field OTP uses for it.
A reference the fiber hands to BEAM code can then be cancelled or read from any
scheduler and still find the wheel that holds the timer.

`send` uses the resident owner's normal routing. Remote pids become distributed
pid sends, and remote `{Name, Node}` destinations become `REG_SEND` operations.
In the ordinary runtime, encoding failure is reported before the desire is
published and returns the source value to the fiber boundary. Once published,
the move-only recipe stays with the parked effect until the scheduler either
commits the common send transaction or settles a typed failure.
`call` sends the ordinary `'$gen_call'` envelope with a monitor-alias reply
tag. Its exact reply or `DOWN` selection and retirement are owned by the
resident request transaction. A remote registered name stays a name target on
`MONITOR_P`, `REG_SEND`, and `DEMONITOR_P`; DREAM does not invent a pid for it.
`multi_call` returns one ordered outcome per input pid, including duplicates,
and retains the exact server-down reason, timeout, unroutable destination, or
reply-decoding error for each slot. A request encoder rejection is preserved in
`ProcessCallError::EncodeRejected`; `EncodingUnavailable` identifies admission
or outcome storage refusal. A typed decode mismatch or projection
refusal keeps the exact reply in its error variant, so a caller can inspect or
retry it without repeating the call. Decoding advances in bounded slices and
parks the fiber between slices; refused typed output storage returns a
source-preserving storage error. In the ordinary runtime, a request
recipe rejection produces the same `ProcessCallError::EncodeRejected` for every
slot before the multi-call desire becomes visible.
A peer disconnect or remote process exit returns `ProcessCallError::ServerDown` with
the BEAM reason as an `OwnedTerm`; a deadline returns `CallError::Timeout`. A native-only
runtime returns `ProcessCallError::Unroutable` for remote destinations because
it has no distribution driver. Each destination's self, route, or admission
failure stays in that slot. Once a sibling is published, it remains owned
through completion or cleanup; fan-out does not resend a committed prefix.

A self-call returns `ProcessCallError::CallingSelf` before publication. A
finite timeout cleans up the alias, monitor, and matching messages already in
the resident inbox before the fiber can use its mailbox again. It does not
cancel accepted server work. The shared request timeout begins after name
resolution and covers admission, publication, and reply waiting.

For `call`, `global` and `via` run `whereis_name/1` under the original fiber
pid, mailbox and dictionary through the ordinary same-pid apply consumer.
Only the name recipe is installed for resolution; the request recipe remains
on the parked original coroutine. A pid result starts the existing monitored
monitor-alias request. Its timeout begins after resolution, including
`infinity`.
Resolver exceptions retain their BEAM details in `CallError::Resolve`; a
non-pid result remains the existing `noproc` failure. If decoding the result
as a pid is refused by projection or storage, `CallError::DecodeRejected`
keeps that exact result and cause instead of reporting `noproc`. Direct calls
retain their native-only route and borrowed, thread-affine Encode inputs.
Native-only process-call registry resolution returns
`ProcessCallError::Unavailable` because it has no BEAM engine.

`send` shares the original-process name resolver. Its sealed message stays
on the coroutine until a pid result enters the existing committed send
transaction. The resolver therefore observes the original pid, dictionary and
unread mailbox while borrowed, non-Send message inputs remain valid across
GC. Successful return acknowledges publication, not recipient processing.
Resolver exceptions and non-pid results return `UnroutableDestination`;
closed resolution returns `ProcessGone`, and resource or encoding admission
returns `EncodingUnavailable`. This copyable effect error intentionally
summarizes other resolver failures instead of retaining exception sources.
`Fiber::call` and `Fiber::multi_call` use their source-preserving result types
for those failures. Native-only send registry resolution remains unroutable,
while direct sends retain their existing route. The superseded resolver child,
message payload and result-route authority are deleted.

`eval` runs the MFA in a transient BEAM process and parks the fiber until it
returns, raises, or reaches its deadline. Raised exceptions retain their class,
reason, and stacktrace. Timeout or fiber exit kills the runner, so abandoned
work does not survive its owner. `eval_terms` accepts heterogeneous
`OwnedTerm` arguments and returns an owned term. A runtime without a BEAM
engine returns `EvalError::Unavailable`. The methods remain on `Fiber` in
native-only builds so a reusable process body can choose a fallback from that
typed capability result; loading a minimal runtime can produce the same result
even in a BEAM-capable build. `eval_mfa` and `eval_terms_mfa` accept an
`erly_symbols::Mfa`, reuse its canonical atoms, and reject an argument-count
mismatch before parking the fiber.

A plain generated `_fiber` import uses that same runner while preserving the
import's declared argument and return types. Missing targets, raised
exceptions, timeouts, and reply decode failures use the same `ImportError`
contract as the generated async and blocking wrappers. Its argument recipes
remain local to the fiber, and its result decoder advances directly over the
owned completion. The async and blocking wrappers use the distinct off-thread
source carrier instead.

An explicit `#[import(process)]` generates a `_fiber` wrapper which seals its
borrowed inputs under the original VM identity before suspending. The existing
Apply desire carries that exact recipe and resumes its decoder on the original
coroutine thread. It has no isolated runner or timeout. A source encoder or
source-retirement incident selects original orderly `system_limit` through the
same coroutine channel and never resumes the failed import. Native-only homes
return typed `Unavailable` while retaining their direct mailbox operations.
Recipe preparation precedes execution admission, including in native-only
builds; encoding incidents still select the original source terminal.

When send tracing is enabled for the fiber pid, `send` emits the ordinary
sender-side `erlang:trace/3` event before delivery. Pid, process-alias, and
local registered-name destinations share one scheduler transaction: all
ordinary and sequential trace events prepare before the payload, and a channel
alias is consumed only after the payload route is ready. A registered-name
event keeps the name as its trace target while routing to the exact pid
observed at admission.

Lifecycle effects accept local and remote pids. A dead local link target
returns `ProcessEffectError::NoProcess`; unlinking an absent link or a peer that
has already exited succeeds. A dead local monitor target returns a
`ProcessMonitor` and queues `Delivery::Down` with reason `noproc`. Remote pids
use Erlang distribution on a named BEAM runtime, including `noconnection`
delivery when the peer is unreachable. A native-only runtime returns
`ProcessEffectError::RemoteUnsupported`. `demonitor` reports whether its
monitor was still active. `monitor_nodes` arms typed topology deliveries and
returns the connected-node snapshot taken after subscription. `trap_signal`
arms one typed OS-signal source; native-only runtimes return
`ProcessEffectError::SignalUnsupported` instead of accepting a subscription
that cannot deliver. A fiber answers a received call with `Fiber::reply`,
preserving the fiber pid as the sender for tracing and sequential-trace
propagation. Reply capabilities are checked against the VM scope installed for
the poll. Low-level test plumbing that omits that scope receives a typed
`ReplyScope(Unbound)` error rather than unwinding the fiber driver.
`exit` is a successful no-op for a missing local pid and queues `DOP_EXIT2` for
a remote pid on a named BEAM runtime. Native-only runtimes report
`RemoteUnsupported`. A fatal self-exit does not resume the coroutine after its
scheduling boundary; a trapping self-exit other than `kill` returns and
delivers the ordinary typed `Exit` message.
`Node::reply` handles a reply capability that moves into detached work, waits
for VM ingress capacity, and rejects one received by another VM. An ordinary
OS thread uses `Node::reply_blocking`.

## Lifecycle and failure behavior

The body returns `Result<(), SelectedNativeExitSource>` and requires `Send + 'static` for typed
reason payloads that cross the body-to-scheduler boundary. `Ok(())` exits
normally. After bounded source preparation and resident construction succeed,
an error becomes the exact process exit reason. If either step fails, the
scheduler uses its existing `system_limit` failed-resume terminal instead of
publishing a partial or approximate reason. A panic is caught at the fiber
boundary and becomes `{rust_panic, Message}`. Dropping a suspended fiber
drives cancellation by resuming the parked coroutine outside an installed
channel so Rust destructors run. A destructor that calls a fiber verb during that
unwind has no scheduler poll to park on: verbs that return a `Result` answer
with their closed-process refusal (`ProcessGone`, `CallError::Resolve(Closed)`,
`EvalError::Unavailable`), and verbs with no refusal to return continue the
unwind. If a fiber body catches the unwind in a loop and repeatedly calls
verbs, `Fiber::check_live` bounds the teardown verb calls (up to 32 calls) and
suspends to leak the coroutine stack (`std::mem::forget`) rather than
spinning inside drop, preserving scheduler thread liveness. An unflushed
remote call is
removed from the distribution monitor and request queues. Once sent, normal
process-exit cleanup demonitors the remote target.

The spawn handshake acknowledges initialization at the first receive operation
or body completion. A panic or error before that point is returned to the
spawner as an initialization failure.

## Safety invariants

This crate contains one deliberate unsafe assertion: `FiberFuture` implements
`Send` even though the underlying corosensei coroutine is thread-affine. The
assertion is sound only while all of these invariants hold:

- A fiber is permanently pinned to its scheduler after its first poll.
- Runtime assembly moves the complete unclaimed scheduler to its final drive
  thread before its first slot and Store home claim.
- Every later poll occurs on the thread recorded by the first poll. Normal
  runtime teardown drops the fiber there as well.
- Values held across suspension are owned; no process-heap borrow escapes a
  poll.

Poll enforces thread identity in release builds. Because `FiberFuture: Send` is
a safe public capability, a wrong-thread drop cannot assume the runtime kept
its lifecycle promise: it deliberately leaks the suspended coroutine rather
than run thread-affine destructors there. Normal same-thread teardown still
force-unwinds the stack and runs destructors. A claimed live Store has no
relocation path, and wrong-home execution is an invariant failure. Keep this
containment and the unsafe implementation in their current narrow module.

The tier deliberately permits ordinary `!Send` locals inside a body. That is
why a suspended fiber remains fixed to its claimed home even when a particular
body happens to contain only `Send` values.

## Scheduling

Fiber traps are event-driven. After one immediate readiness check, a parked
fiber leaves the scheduler's trap poll set. Mailbox arrivals republish receive
parks, and the timer wheel republishes sleep and deadline parks. A fully idle VM
can therefore sleep while fibers are parked instead of scanning every fiber on
each scheduler pass. The doc-hidden raw coroutine test seam is contained as a
native-process fault if it yields without a park desire; a malformed test body
cannot unwind the scheduler.

## Boundaries

This crate owns the coroutine, the `Fiber` handle, the per-poll request channel,
and the one-shot bootstrap registry. `dreamvm-sched` owns resident effects,
mailbox wakeups, timers, distribution queues, and the synthetic module.
`dreamvm-host-runtime` owns public process construction through
`ProcessSpec::fiber`.

It is not a general-purpose green-thread library and does not provide detached
fibers or its own scheduler.

## Verification

- Unit tests in `dreamvm-fiber` cover channel discipline, receive behavior,
  ownership across suspension, panic conversion, and thread-affine drop.
- `crates/dreamvm-sched/tests/fiber_integration.rs` covers bootstrap and process
  lifecycle on a real scheduler.
- `crates/dreamvm-sched/tests/fiber_effects.rs` covers local and remote calls,
  terminal-path monitor cleanup, local and remote pid/registered-name sends,
  scatter/gather, and pg subscription behavior.
- Host-runtime process-tier tests cover spawn handshakes, timeouts, links,
  replies, and failure propagation through the public API.
