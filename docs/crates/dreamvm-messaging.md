# dreamvm-messaging


Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-messaging` defines the typed mailbox vocabulary shared by DREAM's
native process homes. Applications normally import it through
`dreamvm_native::messaging` or `dreamvm_native::prelude` rather than depending
on this crate directly.

For application examples, see
[`docs/reference/rust-sdk/messaging.md`](../reference/rust-sdk/messaging.md).

## Responsibilities

- `Delivery<T>` classifies mailbox terms as calls, casts, ordinary messages,
  monitor downs, trapped exits, subscribed kernel events, or foreign terms.
- `ReplyTo` is the single-use reply capability extracted from a valid
  `'$gen_call'` envelope.
- `Request` associates an encoded request with its encoded and decoded reply
  type. The crate re-exports `#[derive(Request)]`.
- `Dest` and `IntoDest` describe the destination forms available inside a
  native process: pids, registered names, `{name, node}`, `global`, and `via`.
  `Dest::resolve` answers the forms an `Env` can settle on its own: a pid, a
  registered name, and a `{name, node}` naming this node, which OTP's `do_send`
  also resolves through the local name table rather than the distribution path.
  A `{name, node}` naming a peer, `global`, and `via` need a runtime resolver.
- `gen_call_send` constructs the in-scheduler client request and returns the
  monitor ref used to match either its reply or its `DOWN`.
- `DownObject` preserves whether a process monitor targeted a pid or a
  registered `{Name, Node}` pair.
- `ProcessMonitor` and `ProcessEffectError` provide the common vocabulary for
  links and monitors across fiber, async, and thread process homes.

`ProcessMonitor` distinguishes lifecycle references from unrelated refs, but
does not act as an owning VM capability. The process applying `demonitor`
decides ownership from its own monitor set. A canonical handle minted by a
different process or VM is absent from that set and is therefore an idempotent
no-op.

The crate owns protocol shapes, not process execution. Scheduler admission,
mailbox waiting, VM-scoped handles, timeout policy, and process-home APIs live
in higher layers.

Node-qualified destinations and node-up/down deliveries carry
`erly_symbols::NodeName`, not an unvalidated string or a general-purpose atom.
The scheduler converts that identity to a BEAM atom only when constructing a
term or distribution frame. A malformed atom that resembles a node event stays
`Delivery::Foreign`, preserving the original mailbox value.

## Wire compatibility

`classify` accepts all three `gen:reply_tag()` forms used by OTP:

- `{FromPid, Ref}`, used by the local call path without a timeout;
- `{FromPid, [alias | Ref]}`, used by timeout-aware and remote call paths;
- `{FromPid, [[alias | Ref] | Extra]}`, used by `gen_server:multi_call/4`.

A call whose payload does not decode as `T` becomes
`Delivery::Foreign(original_term)`. DREAM does not expose a `ReplyTo` for a
partially decoded call, and it preserves the complete original term. This
keeps protocol mismatches visible to the receiver and leaves the caller to
follow its normal timeout behavior.

`gen_call_send` emits the plain-reference form expected by the scheduler's
selective receive path. Off-VM callers use a process alias managed by the host
runtime, where a timed-out call can cancel its alias and safely discard a late
reply. Like OTP, an in-scheduler synchronous call to the caller's own pid is
rejected as `calling_self` before DREAM creates a monitor or sends a message;
the caller maps that typed error to an exit.

Process-monitor `DOWN` messages expose their fourth element as `DownObject`.
Direct pid monitors produce `DownObject::Pid`; registered-name monitors produce
`DownObject::NameOnNode`, retaining both the name and node from the original
monitor target.

## Ownership and suspension

Every `Delivery<T>` owns its data. `Foreign`, `Down`, `Exit`, and pg group
values use the application-facing `OwnedTerm` rather than borrowing from a
movable process heap. A native process can therefore keep a delivery across a
cooperative suspension or move it to another task when `T` is `Send`.

In the default composition, `Delivery::as_foreign_term()` returns a
`TermRef` only for `Delivery::Foreign`. In the selected composition it returns
the canonical `OwnedTerm` reference instead. Down and exit reasons are already
owned fields; decoded variants contain `T`. Unknown node-down reasons use the
same owner through `NodeDownReason::Foreign`.

Selected classification is one bounded, move-only transaction. A
`SelectedDeliverySession<T>` owns one canonical source and advances the NIF
decode workspace under an explicit budget. The same semantic document both
recognizes OTP envelopes and decodes `T`; a typed mismatch returns
`Delivery::Foreign` with the untouched source rather than starting a second
walk. Arbitrary nested reason, group, and reply-tag values are selected as
ordered same-backing child owners only after classification succeeds. Every
capacity or projection rejection returns the exact source or session.

Do not change `Delivery` to borrow from an `Env` or process heap. Doing so
would make the ordinary receive, match, suspend, and resume flow unsound or
needlessly restrictive.

## Reply routing

`ReplyTo` is consumed by a reply, preventing accidental double replies. A
process body should reply through its local context:

- `AsyncCtx::reply`
- `ThreadCtx::reply`
- `Fiber::reply`

Those paths preserve the receiving process as the sender for tracing and
sequential-trace propagation. Async detached work uses `Node::reply`; an
ordinary OS thread uses `Node::reply_blocking`. Both wait for VM ingress
capacity. Process-home receive paths bind `ReplyTo` to their VM; a process
context or `Node` rejects a capability from another VM before routing its
canonical pid or alias values. In the selected composition, detached replies
retain the exact reply tag and `Send + 'static` payload as one move-only source.
The scheduler prepares its destination-owned tuple only after ordered ingress
accepts that source; capacity retry never rebuilds or replays it.

The hidden `ReplyScope` wrapper is purpose-specific vocabulary over the
runtime's shared `VmIdentityDomain`, not a separate allocation identity.
Scheduler siblings therefore validate reply capabilities against the same
domain used by their process and port tables.

`ReplyTo::reply_in_env` is the separate non-suspending path for an unscoped
capability parsed from a raw gen-call envelope inside an in-scheduler `Env`.
It rejects the VM-scoped capabilities returned by process-home receive APIs.

## Kernel events

`classify` recognizes signals, node topology changes, and `pg`
membership events only when their `KernelMask` bit is enabled. `PgJoin` and
`PgLeave` retain the subscription ref from the wire, so a process with several
monitors can route each delta to the right subscription. A protocol may use a
tuple that resembles a kernel event without having it captured unless the
process subscribed to that event source.

## Dependencies

The crate depends on:

- `dreamvm-term` for canonical owned terms and default detached storage;
- `dreamvm-nif` for default scoped codecs and selected bounded owned codecs;
- `dreamvm-bif-traits` for `EnvOps`, `KernelMask`, and signal vocabulary;
- `dreamvm-error` for shared exception types;
- `erly-symbols` for canonical atoms, pids, and references; and
- `dreamvm-nif-derive` for `#[derive(Request)]`.

It intentionally has no dependency on Tokio, the process table, or the
scheduler. Runtime effects cross `EnvOps` or an opaque VM scope supplied by the
runtime facade.

## Verification

Unit tests cover envelope classification, preservation of foreign terms,
destination conversion, reply wire shapes, and kernel-event gating. The
`tests/tribunal.rs` trybuild suite checks the `Request` derive and the owned
delivery guarantees at compile time.

`tests/oracle.rs` reads a committed ETF transcript captured from OTP 29.0.5.
It passes the messages emitted by `gen:call`, `gen:send_request`,
`gen_server:multi_call/4`, `pg:monitor/1`, and `net_kernel:monitor_nodes/2`
directly to the classifier. The test checks reply routing and tag preservation,
pg subscription identity, and the map form of node topology info. The inline
import tests also classify the transcript's real `error:undef` stack, including
its top MFA and argument-list form.

Regenerate the transcript with `cargo xtask gen-messaging-oracle`. Because pids,
refs, connection ids, and generated escript module names vary between runs,
`cargo xtask gen-messaging-oracle --verify` compares a stable structural
projection against a fresh OTP capture. Malformed node-info messages cannot be
emitted by `net_kernel`; constructed unit tests cover that defensive input
boundary and verify that malformed messages fall through as foreign terms.

The selected unit suite additionally covers bounded classification, exact
source conservation, same-backing `DOWN` reason selection, pg group selection,
and kernel-mask fallthrough without a legacy term view.
