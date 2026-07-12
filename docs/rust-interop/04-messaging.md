# 04 -- Messaging: Delivery, typed requests, replies, selective receive

## The mailbox stays untyped; typing happens at receive

A BEAM mailbox is an open world: any process, in any language, can send
any term to a pid, and `!` always succeeds. The receive contract tells
that truth instead of fighting it:

- The mailbox holds terms. There is no typed mailbox, no hybrid
  encoding path, and no sender-side knowledge of what kind of process
  is receiving (that property -- sender ignorance -- is what keeps
  Elixir code Rust-unaware).
- Typing happens exactly once, at receive, via the codec:
  `recv::<Inbound>()` decodes into YOUR protocol enum and classifies
  the OTP envelope in the same step.

```rust
#[derive(Decode, DecodeRef)]
#[term(untagged)]
enum Inbound { Plan(PlanRoute), Ctl(PlannerMsg) }

match fib.recv::<Inbound>() {           // recv returns Delivery directly --
                                        // the open world is an arm, not an Err
    Delivery::Call { msg: Inbound::Plan(p), from } => { .. from.reply(env, r)? .. }
    Delivery::Cast(Inbound::Ctl(c))               => ..,
    Delivery::Info(other)                          => ..,
    Delivery::Down(ref_, pid, reason)              => ..,
    Delivery::Exit(pid, reason)                    => ..,
    Delivery::Foreign(raw)                         => log_unexpected(raw),
}
```

`Delivery<T>` unwraps the OTP envelopes (`'$gen_call'`, `'$gen_cast'`,
DOWN, EXIT) exactly once -- an Elixir `GenServer.call` and a Rust-tier
`.call()` land in the SAME match arm, which is the design law made
visible.

**The open-world arm is mandatory -- and the enforcement is free
(macro-spike adjudicated).** `Delivery::Foreign(OwnedTerm)` carries
anything that decoded as none of your protocol; receive-side
"exhaustiveness" means *decode-closed* -- your protocol plus the open
world -- never *wire-closed*. The mechanism: `Foreign` is a variant of
`Delivery` ITSELF, so rustc's ordinary match-exhaustiveness makes it
unskippable -- no derive rule needed, and your protocol enum carries
NO catch-all variant (adding one would double-model the open world).
The derive's whole job is that untagged decode can MISS: a term
matching no variant lands in `Delivery::Foreign` with its bytes
intact. (`#[term(untagged)]` unions are decode-only for the same
open-world reason; variants must be NEWTYPE -- one unnamed field --
and first-match ambiguity between structurally overlapping variants
remains the documented footgun with a lint on the trigger list.)

## Typed requests and replies

```rust
pub trait Request: Encode { type Reply: Encode + Decode; }
```

(`Reply` demands BOTH bounds on the trait -- spike-adjudicated. A
reply always goes on the wire (the server encodes it), so `Encode` is
honest, not convenience; and putting it on the associated type lets a
generic server -- `fn serve<R: Request>(.., reply: R::Reply)` --
compile bound-free where the caller-half-only trait fails with a late
E0277 at the reply site. Cost is nil: a reply the Rust side only ever
decodes carries an unused derive.)

One `Request` impl per call shape, defined once in the protocol crate,
consumed by every caller: `env.call` (fiber), `ServiceClient::call`
(async, hyper-client feel), `Node::call` / `call_blocking` (external /
thread), `Vm::call_typed` (tests) -- and by Elixir as a plain
`GenServer.call`, since the encoding is an ordinary tagged term.

**The reply capability is data.** `Delivery::Call` carries `ReplyTo`
(a typed reply port -- the receiver answers without knowing who asked
or what language they speak): `from.reply(env, value)` in-VM,
`from.reply_via(&node, value)` off-VM. Deferred reply = keep the
`ReplyTo` and answer later; no machinery. `reply` is POLE-GENERIC
(`reply<S: Pole>(&mut Env<'_, S>, ..)`) -- replying is a SEND, not a
suspend, so a Home-1 callback holding a `NoSuspend` env replies
exactly like a fiber does (walk-caught fix; a suspend-gated reply
would have been a compile wall on the callback tier). On the wire this is the
alias-backed gen_call idiom (`{'$gen_call', {alias-From}, Msg}`), so
late replies after a caller timeout drop silently, BEAM-faithfully.
(Naming note: the type is `ReplyTo`, not the archive's `From` -- a
type named `From` shadows `core::convert::From` for every
glob-importing user; spike-caught.)

**The defer discipline (the reentrancy law).** Never BLOCK a callback
on an outbound call while holding an un-replied `ReplyTo`. If serving A's
call requires calling B -- and B may (transitively) call back into you
-- an awaited outbound call is the classic virtual-actor deadlock
(Orleans-class: A waits on B, B waits on A's mailbox). BEAM's shape
dissolves it and this design keeps it: fire the outbound work as a
message (`call_nb` / spawn a task), STASH the `ReplyTo`, return to the
receive loop, and reply when the answer arrives. The hazard is
tier-independent: a fiber parked in `env.call` serves NO inbound
deliveries while parked (ref-matching leaves them queued), so a cyclic
call graph deadlocks there exactly as a Home-1 callback that `.await`s
an outbound call does. gen_server authors know this law from BEAM
("never call yourself"); the typed surface does not repeal it.
Lint DVM-L043 watches the syntactic cases.

Server side, the same `Request` types arrive through the erly
`GenServer` callbacks (Home 1) or `Delivery::Call` (fiber) -- one
protocol definition end to end.

## Selective receive: `recv_refs` (ref-set matching)

The native analog of `receive ... after` is deliberately narrow in
v0.8: **match by reference equality, at the fixed positions BEAM's own
reply shapes put refs** (`{Ref, Reply}`, `{'DOWN', Ref, ..}`,
`{timeout, Ref, ..}`), up to a small set of refs, with an optional
deadline.

```rust
// scatter..
let pending: Vec<PendingReply<Quote>> = peers.iter()
    .map(|p| env.call_nb(p, GetQuote { .. })).collect();
// ..gather
let first = fib.recv_refs(&refs, Deadline::ms(500))?;
```

Semantics: parks until a message matching one of the refs arrives (or
is already queued), removes THAT message only, leaves everything else
in place, and does not disturb the interpreter's selective-receive
position (`save_ptr`). Timeout arms a dedicated wheel kind and resolves
as a typed `Err(Timeout)`.

**Who consumes this seam** (authoritative statement in
`03-env-and-suspend.md` "Who may suspend"): the fiber tier and the
in-scheduler native-receive contexts -- the two places a caller parks
on the mailbox-await machinery. The async and thread tiers never touch
it: their `call` replies route through the channel-backed alias and
they wait in their own idiom. `recv_refs` is a `Fiber` verb; the
in-scheduler equivalent is the internal await outcome the substrate
reserves.

Why ref-only is the right v0.8 cut (adversarially re-derived, then
verified against the shipped inbox):

- Every native-receive consumer v0.8 actually creates is covered:
  gen_call clients (reply ref + monitor ref -- the two-ref set),
  monitors, timers, `receive..after`, scatter-gather (N refs), and
  classified `recv` (take-first + match in the handler).
- The patterns that look like they need shape-matching are covered by
  BEAM's own idioms, which we document rather than re-invent:
  *postponement* is a client-side stash (that is literally what
  gen_statem's postpone is internally), and *priority/out-of-band*
  delivery is the already-shipped EEP-76 priority-message mechanism --
  a send-side property, orthogonal to receive matching.
- No user code runs in the scheduler's inbox path. That invariant is a
  trust boundary, not a capability limit, and it is the reason
  predicates are excluded.

**Provably not a one-way door.** The widen-later path was checked
structurally: the reserved outcome variant is uninhabited (its payload
is free to change until first inhabited); authors call verbs, never
name the payload; the inbox scan machinery is matcher-agnostic (it
already runs arbitrary internal predicates); and the wake path carries
no matcher at all. A future structural-pattern matcher (a compiled,
closed term-shape object -- still no user closures in the inbox path)
slots into the identical scan as a purely additive verb. The one thing
we must NOT spend now is the good name: **the ref verb is `recv_refs`;
`recv_matching`/`recv_pattern` stay reserved** for the structural form
if evidence ever forces it.

## The kernel is message-shaped: system events in the same receive

The OTP-module sweep's unifying find: BEAM's kernel already converts
three classes of async event into mailbox messages -- OS signals
(`os:set_signal` routes SIGTERM/SIGHUP/USR1.. to a handler process),
node topology (`net_kernel:monitor_nodes/2` delivers
`{nodeup|nodedown, Node, Info}` with reasons), and pg group membership
(`pg:monitor_scope` delivers an initial snapshot then join/leave
deltas). DREAM's native processes are the first non-BEAM code that can
consume that model natively, and `Delivery` is its natural home:

```rust
env.trap_signal(Sig::Term)?;            // opt-in, like trap_exit
let topo = env.monitor_nodes()?;        // nodeup/nodedown as mail
let ring = env.pg_monitor("workers")?;  // snapshot + live deltas

match fib.recv::<Inbound>() {
    Delivery::Signal(Sig::Term)        => drain_and_stop(),
    Delivery::NodeDown(node, info)     => reroute(node, info.reason),
    Delivery::PgLeave(group, pids)     => shrink_ring(pids),
    Delivery::Call { msg, from }       => ..,
    ..
}
```

One receive loop for calls, casts, socket data, timers, OS signals,
and cluster churn -- no self-pipes, no sidecar signal task, no
membership poller. Each source is opt-in (the verbs above; nothing
arrives unrequested), and each rides plumbing the runtime already owns
(the signal server, the nodes monitor, pg's monitor protocol). For the
Rust audience this is three of the ecosystem's worst papercuts --
signal handling, cluster membership, group watching -- answered by one
existing concept.

(Active-mode sockets -- `{active, N}` credit-based delivery of
`{packet, N}`-framed data as messages -- are the same shape and the
natural fourth member; they are adjudicated in `open-questions.md`
since the async tier's tokio idiom already covers raw throughput
shapes.)

**C7 landed shape (2026-07-12).** Signals and node topology landed as above,
with two refinements the illustration predates: `trap_signal` is infallible
(`env.trap_signal(Sig)`, no `?` -- arming records the subscription and the
scheduler arms the OS watcher; there is no verb-time failure), and `Sig` /
`KernelMask` live in `dreamvm-bif-traits` (the lowest layer `ProcessFlags` and
the Env verbs share) rather than in the messaging crate, which re-exports them.
`pg_monitor` is DEFERRED to the Phase-D fiber-await tier: returning the group
snapshot synchronously needs the in-scheduler gen_call await (the same
primitive that lands `multi_call`'s in-scheduler form; the off-VM async +
thread twins `Node::multi_call` / `Node::multi_call_blocking` shipped instead). The pg DELTA path is already live -- a
native process armed via the PG mask classifies an incoming `{Ref, join|leave,
Group, Pids}` as `Delivery::PgJoin`/`PgLeave` today; only the verb that issues
the `{monitor, Group}` gen_call and awaits its snapshot waits on the fiber
tier. See `10-increments.md` C7 STATUS.

## Receive idioms (documented, not primitives)

- **Idle timeout (the `{noreply, State, Timeout}` analog):** the fiber
  spelling is `fib.recv_for(deadline) -> Result<Delivery<T>,
  RecvTimeout>` -- adjudicated over a defaulted `recv(Deadline)`
  argument because the common `recv()` stays argument-free and the
  timeout is an explicit `Err(RecvTimeout)` arm, not a sentinel value.
  (The landed D3 spelling; a fiber mailbox never closes, so the error
  is a unit struct -- the SDK aliases it `FiberRecvTimeout` beside the
  thread tier's two-variant `RecvTimeout`.) The callback tier's spelling
  is `Flow::NoReplyTimeout(ms)`. Both walk-verified.
- **Stash:** keep a `Vec<Delivery<T>>` of not-now messages, drain it on
  state change. The gen_statem-postpone shape in five lines of user
  code.
- **Priority prefix:** EEP-76 priority sends jump the queue at the
  send side; a take-first loop naturally drains them first. Nothing to
  build.
- **Drain-at-shutdown:** on terminate, loop `try_recv` + `recv_refs`
  for known outstanding replies with a short deadline; anything else is
  `Foreign` and logged.

## Sending

`env.send(dest, msg)` mirrors `!`: sending to a dead pid succeeds
silently (BEAM semantics); `SendError` is reserved for structurally
invalid targets. `IntoDest` covers `Pid`, registered names,
`(name, node)`, `{global, Name}`, and via-tuples (`{via, Mod, Name}`
resolves through the via-module exactly as OTP's `gen` does) -- the
full OTP destination grammar, so idiomatic Elixir addressing reaches
native processes and vice versa. Off-process contexts send through `Node` (bounded
ingress -- external producers get backpressure, they do not grow VM
memory). Cross-process messages are copied into receiver-owned storage
at the boundary (and, for fiber receivers, land off-heap by the tier's
`message_queue_data` contract -- `03-env-and-suspend.md`).

**seq_trace tokens propagate through native sends (superpower,
OTP-native).** OTP's seq_trace is a message-borne token that follows
causality across processes and nodes with zero app cooperation --
distributed tracing the Rust ecosystem reconstructs painfully with
span-context plumbing. `Env` carries the current token ambiently, and
every `send` / `call` / `eval` / `reply` stamps it, exactly as BEAM
code does implicitly -- so a request traced from a Phoenix controller
propagates through a Rust planner into an Elixir twin and back,
cross-node, with the native hops indistinguishable from BEAM hops.
Nothing to opt into; carrying the token is part of what "a real BEAM
process" means here.

## C2 landed shape (2026-07-11)

The vocabulary landed in the `dreamvm-messaging` crate (layer 5:
`dreamvm-term` + `dreamvm-nif` + `dreamvm-bif-traits` + `dreamvm-error`)
-- `Delivery` + `classify`, `ReplyTo`, `Request` + `#[derive(Request)]`,
`Dest`/`IntoDest`, and the `gen_call_send` client wire helper. Three
refinements against the shipped tree, recorded here as the authority:

- **`Delivery::borrow` is `Option`, not `Result`.** Only the `Foreign`
  arm carries a raw backing (`Down`/`Exit` reasons are already owned
  `OffHeapTerm` slots, the decoded arms hold `T`), so there is no error
  to report -- just arms with no raw backing. This refines `03`'s
  "fallible" wording; the per-variant-`Msg<T>` alternative stays
  rejected.

- **The Foreign-call timeout choice.** A `{'$gen_call', From, Msg}`
  whose inner `Msg` fails to decode classifies as `Foreign(whole
  original term)` with the `ReplyTo` NOT extracted -- the caller's
  monitor/alias fires its timeout, exactly as a BEAM `gen_server:call`
  to a server that ignores the request times out. Never a partial
  consume.

- **The in-scheduler gen_call physics (plain-ref, not alias).** The
  `04` sketch writes the modern alias-backed From (`{self, [alias|Ref]}`)
  as the one gen_call idiom. For the IN-SCHEDULER specialist (the A5
  `AwaitMailbox` consumer, this increment's gate), `gen_call_send`
  emits OTP's **local-infinity plain-ref From** (`{self, Mref}`)
  instead -- `gen.erl` `do_call/4` uses exactly this form for a local
  call with `infinity` timeout, and its reply `{Mref, Reply}` is the
  shape the shipped A5 `take_matching` scan matches (a bare ref at
  tuple element 0). The alias form's reply `{[alias|Ref], Reply}`
  buries the ref inside an improper list at element 0, which the
  shipped scan does NOT probe, AND minting a routable alias needs an
  `Env` alias verb that does not exist yet -- so the alias form is the
  OFF-VM / tokio caller path (over the R1 channel-alias, C3), whose
  reply routes through the channel, not the mailbox scan. `classify`
  still accepts BOTH From shapes on the RECEIVE side (independent of
  the scan), so an inbound alias-form call from a future off-VM caller
  already unwraps correctly. If a future increment wants the alias
  form to park in-scheduler, it must (a) add an alias-mint `Env` verb
  and (b) widen `mailbox_await_ref_match` to probe inside `[alias|Ref]`
  at element 0 -- both additive.

`Dest`/`IntoDest` land the full grammar; `Dest::resolve` handles a pid
and a local registered name (`whereis`) now, and reports
`DestError::NeedsResolver` for `{name, node}` / `{global, _}` /
`{via, _, _}` -- those route through `global:`/`M:whereis_name/1` via
the non-suspending apply / `Node` handle, which lands with C3.

Proofs: 16 unit tests in `dreamvm-messaging` (classify all arms + both
From shapes, borrow, `ReplyTo::reply` both forms over a real `Env`,
`gen_call_send`, `Dest`), the tribunal F3-positive (a `TermRef` from an
owned `Delivery` held across the suspend probe compiles), and the
end-to-end call-over-await proof on a real scheduler
(`dreamvm-sched/tests/gen_call_specialist.rs`): a native client parks
on the A5 seam, a server unwraps the request with `classify` and
answers through the real `ReplyTo` wire, and the client resumes with a
reply that decodes to the typed `Pong`. The gen_server-home typed
service adoption (additive `Request`/`ReplyTo` example, not a rewire of
erly's core classify) rides the host-runtime lane.

## C2b landed shape (2026-07-11): the server-side close

"The same `Request` types arrive through the erly `GenServer` callbacks"
is now realized. `dreamvm-host-runtime`'s `TypedGenServer` is the typed
callback twin of C2's caller half: `handle_call` receives the DECODED
`Request` and returns a `TypedCallReply<R::Reply, State>` the layer
encodes back through the envelope; `handle_cast` / `handle_info` receive
decoded protocol values. `spawn_typed_gen_server::<T>` is a thin adapter
(`TypedAdapter<T>: GenServer`) over C1's `spawn_gen_server` -- ADDITIVE:
the raw `erly_etf::Term` callback layer stays for first-party
zero-conversion hosts. So one `Request` protocol type now serves an
Elixir `gen_server:call`, a native `Node::call`, and the service impl,
end to end.

The decode-miss follows `Delivery::Foreign`'s open-world philosophy,
server-side: a payload that decodes as none of the protocol routes to a
REQUIRED `TypedGenServer::handle_foreign` arm (no default impl -- the
same unskippability the `Foreign` variant buys the fiber receiver). A
foreign CALL is left un-replied (the adapter hands the envelope to
`CallReply::Defer` and never answers -- the caller's monitor/alias times
out, exactly as `classify` drops a foreign `$gen_call` caller-side); a
foreign cast / info continues. Two adjudicated shapes: (1) exit reasons
in `TypedCallReply` / `ForeignReply` stay `erly_etf::Term` (a stop
reason is an open exit term, as `Delivery::Exit`'s reason already is --
the codec does not type it); (2) the typed deferred-reply family
(`{noreply, ...}` holding the reply capability to answer later) is
absent in v0.8 -- a typed defer needs a reply capability threaded out of
the static callback the C1 boundary does not carry, so defer through the
raw `CallReply::Defer` until it lands. Known cost: decoding at the C1
callback boundary pays a DREAM -> ETF -> DREAM conversion round trip (the
inbound term was a DREAM mailbox term the drive loop converted to ETF for
the envelope; the codec converts it back to decode) -- one codec decode,
not a double-decode, and the price of staying strictly additive over the
C1 drive loop; a typed fast-path decoding from the original DREAM term is
a bounded perf follow-up.

Proofs: `dreamvm-host-runtime/tests/typed_gen_server_roundtrip.rs` -- ONE
`Add` protocol type serving (a) a native `Node::call` over `HeadlessVm`,
(b) a raw wire `{'$gen_call', {From, Mref}, {add, A, B}}` (the Elixir
stand-in, hand-built to prove a non-Rust caller reaches the typed
service), and (c) a garbage call routing to `handle_foreign` un-replied
while the service survives (observed via a follow-up call's foreign
tally). The C3b SDK's `process` module re-exports the typed layer; the
"two term worlds" note in the SDK scope doc + `dreamvm-native` module
docs is collapsed to "closed by C2b".
