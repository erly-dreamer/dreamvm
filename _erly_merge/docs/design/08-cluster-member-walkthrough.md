# 08: Cluster-member walkthrough

> **Status: target shape, not buildable today.** This
> walkthrough references crates that exist as drafted scope
> docs but have not been implemented yet: `erly-node-tokio`,
> `erly-genserver-tokio`, `erly-supervisor-host-tokio`,
> `erly-pg-host-tokio`. The example sketches the shape these
> crates will compose into. Per the buildout plan, those
> crates land across Waves 5 -- 8. Read this doc as design
> intent; do not paste-and-run.

This document is a worked end-to-end example of building a
Rust-side BEAM cluster member using the erly toolbox. It
serves as the long form of Pattern H from
`07-concurrency-patterns.md`. The example chosen is a
**distributed feature-flag service**: a Rust process that
joins a BEAM cluster as a visible node, holds a per-flag
key/value table, responds to `gen_server:call` from peers
asking for flag values, and pushes flag changes to peers via
`pg`.

This walkthrough assumes the tokio path (`erly-node-tokio`,
host-tier-1-tokio crates exist). The blocking equivalent is
mechanically similar; see "Blocking variant" near the end.

## Topology

```
  +-----------------------------+
  |   Rust controller process   |
  |                             |
  |  +-----------------------+  |
  |  |   FeatureFlagService  |  |     gen_server-shaped local process
  |  |    (state: HashMap)   |  |     registered as 'feature_flags'
  |  +-----------+-----------+  |
  |              |              |
  |              | mailbox      |
  |              v              |
  |  +-----------------------+  |
  |  |    erly-node-tokio   |  |     listener + per-peer tasks
  |  |  (NodeName, Mailboxes,|  |
  |  |   register_name, etc.)|  |
  |  +-----------+-----------+  |
  |              |              |
  |              | tokio TCP    |
  |              v              |
  +--------------|--------------+
                 |
                 | dist protocol
                 v
       +---------+---------+
       |   BEAM cluster    |        peer-side BEAM nodes
       | (other OTP nodes) |
       +-------------------+
```

The Rust process IS a BEAM node in this topology. Peers
connect to it by name; it responds to gen_server-shaped calls;
it participates in `pg` for cross-cluster broadcast of flag
changes.

## Dependencies

`Cargo.toml`:

```toml
[dependencies]
# Tokio runtime
tokio = { version = "1.40", features = ["full"] }

# erly core (sans-io)
erly-symbols = { workspace = true }
erly-etf = { workspace = true }

# erly node (the substrate)
erly-node-tokio = { workspace = true }

# Hosts: gen_server + supervisor + pg
erly-genserver-tokio = { workspace = true }
erly-supervisor-host-tokio = { workspace = true }
erly-pg-host-tokio = { workspace = true }
```

No capability clients (`-blocking` / `-tokio`) are needed for
this example because we are the SERVER side, not a client.

## Bringing up the node

```rust
use erly_node_tokio::{Node, NodeConfig, NetKernelStrategy};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = NodeConfig {
        name: "ff_controller@10.0.0.1".parse()?,
        cookie: read_secret("/etc/erly/cookie")?,
        listen_addr: ([0, 0, 0, 0], 0).into(),  // auto-port
        epmd: true,
        net_kernel_strategy: NetKernelStrategy::Standard,
        // ... other config ...
    };

    let node = Node::start(config).await?;
    eprintln!("Listening on {}, EPMD-registered port {}",
        node.listen_addr(), node.epmd_registered_port());

    // ... see below ...

    node.run_until_shutdown().await
}
```

`Node::start` performs:
1. Binds a tokio TCP listener on `listen_addr`.
2. Registers with EPMD (if configured) advertising the listener port.
3. Spawns the accept task -- when a peer connects, the Node
   spawns a per-peer task running the dist handshake and then
   the message-routing loop.
4. Allocates the local node identity (creation u32, atom-cached
   self_pid pattern from `erly-rpc`).

`Node` is now ready. Peers can connect to `ff_controller@10.0.0.1`
and send `gen_server:call` to local processes.

## Defining the feature-flag service

```rust
use erly_genserver_tokio::{GenServer, CallReply, InfoReply};
use erly_etf::{Atom, Term};
use erly_symbols::Pid;
use std::collections::HashMap;

#[derive(Default)]
struct FeatureFlagService {
    flags: HashMap<String, Term>,
}

enum FfCall {
    Get { name: String },
    Set { name: String, value: Term },
    List,
}

enum FfReply {
    Value(Option<Term>),
    Ok,
    All(Vec<(String, Term)>),
}

impl GenServer for FeatureFlagService {
    type Init = ();
    type CallMsg = FfCall;
    type CastMsg = ();
    type Reply = FfReply;

    async fn init(_: Self::Init) -> Result<Self, GenServerError> {
        Ok(Self::default())
    }

    async fn handle_call(&mut self, msg: FfCall, _from: Pid)
        -> CallReply<FfReply>
    {
        match msg {
            FfCall::Get { name } => CallReply::Reply(
                FfReply::Value(self.flags.get(&name).cloned())
            ),
            FfCall::Set { name, value } => {
                self.flags.insert(name.clone(), value.clone());
                // Broadcast via pg to peer subscribers (see below).
                broadcast_change(&name, &value).await;
                CallReply::Reply(FfReply::Ok)
            }
            FfCall::List => CallReply::Reply(
                FfReply::All(self.flags.iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect())
            ),
        }
    }
}
```

The `GenServer` trait shape is OTP-faithful in its core (init,
handle_call, handle_cast, handle_info, terminate). The scope
doc for `erly-genserver-tokio` enumerates which OTP-25+
extensions land at v0.1 (likely `handle_continue` is in;
`format_status` / `enter_loop` deferred).

**Decoding `FfCall` from incoming Term**: handled by the
`GenServer` trait machinery. The peer sends `{Tag, Args}` as a
Term; the trait's incoming dispatch converts via a consumer-
supplied `try_from_term` impl on `FfCall`. Boilerplate that a
derive macro could generate; out of scope for this walkthrough.

## Wiring up the supervisor and pg

```rust
use erly_supervisor_host_tokio::{
    SupervisorHost, RestartStrategy, RestartIntensity, ChildSpec,
};
use erly_pg_host_tokio::PgHost;

// Inside main(), after Node::start:

let sup = SupervisorHost::with_node(
    &node,
    RestartStrategy::OneForOne,
    RestartIntensity::default(),  // 1 restart per second by default
);

// `start_child_registered` spawns the child AND registers the
// name atomically -- a peer call cannot land in an unnamed
// mailbox in between the two operations. (Per OTP's
// gen_server:start_link/4 with the `name` option.)
let ff_pid = sup.start_child_registered(
    ChildSpec::permanent(
        "feature_flag_service",
        move |ctx| async move {
            erly_genserver_tokio::spawn_genserver(
                ctx,
                FeatureFlagService::default(),
                (),  // init args
            ).await
        },
    ),
    "feature_flags".into(),  // registered name
).await?;

// Local pg scope so peers can subscribe to flag-change broadcasts.
let pg_scope = PgHost::with_node(&node, "ff_changes".parse()?).await?;
pg_scope.join("subscribers".parse()?, ff_pid).await?;
```

Now:
- The supervisor has one permanent child (`feature_flag_service`)
  with restart-policy `OneForOne`. If the child dies, the
  supervisor restarts it (subject to RestartIntensity).
- The child is registered atomically as `feature_flags` so
  peers can address it via
  `{feature_flags, 'ff_controller@10.0.0.1'}`.
- The pg scope `ff_changes` exists locally with a `subscribers`
  group containing the `ff_pid`. Peer-side pg participants
  joining the same scope see this membership.

### How `start_child_registered` actually achieves atomicity

The supervisor spawns the child task in a "registering" mode:
1. The supervisor calls `Node::reserve_name(name)` which
   atomically allocates a fresh `Pid` AND inserts a
   placeholder entry binding `name -> Pid` in the Node's
   name registry, returning `Err({already_started, OtherPid})`
   if the name was already bound.
2. The supervisor spawns the child task with that pid.
3. The child task initialises via the user's `init()`
   callback; the registered name is already bound to the
   child's pid, so any peer call to `{name, node}` lands in
   the child's mailbox (which is created during reserve_name).
4. If `init()` returns `Err`, the supervisor calls
   `Node::unregister_name(name)` AND terminates the task.

The atomicity is not "register and spawn happen in one
syscall." It is "the registered name binds to the new pid
before the supervisor returns it, and any peer call that
races with start arrives at a mailbox that exists (created
during reserve_name) -- the messages buffer until init
returns, at which point handle_info / handle_call run.""

This matches OTP's `gen_server:start_link/4`'s `{name, ...}`
option semantics: register-before-init, deliver-after-init.

### When the lower-level `start_child` + `register_name` is fine

If a name is NOT pre-advertised to peers (peers only learn it
via the result of this start operation, e.g., the supervisor
returns the pid which the caller then advertises), then
`start_child` followed by `register_name` is fine -- there's
no race because no peer knows the name yet.

The racy case is specifically pre-advertised names: a name
that peers already know about before this start completes
(perhaps because it was hardcoded in their config, or
advertised in a prior message). For those,
`start_child_registered` is required to avoid the noproc
window.

## Broadcasting changes via pg

The broadcaster captures the `pg_scope` and `node` handles
created in `main()` so they can be sent into spawned tasks:

```rust
async fn broadcast_change(
    pg_scope: &PgHost,
    node: &Node,
    name: &str,
    value: &Term,
) {
    let subscribers = pg_scope.get_members("subscribers".parse().unwrap()).await;
    let msg = Term::Tuple(vec![
        Term::Atom("flag_changed".into()),
        Term::String(name.into()),
        value.clone(),
    ]);
    for subscriber_pid in subscribers {
        // Node::send routes to local or remote pids.
        node.send(SendTarget::Pid(subscriber_pid), msg.clone()).await.ok();
    }
}
```

For wiring into the gen_server's `handle_call`: the
gen_server owns clones of `pg_scope` and `node` (passed via
`spawn_genserver`'s args) and calls `broadcast_change`
from inside `handle_call` after applying the state update.

`PgHost::get_members` returns the cluster-wide membership of
the group (modulo `pg`'s eventual consistency). The Node's
`send` API routes per pid: local pids land in their mailbox,
remote pids serialise and ship via the per-peer task.

## Peer-side BEAM code that consumes this

```erlang
%% From any BEAM node connected to 'ff_controller@10.0.0.1':

%% Synchronous get/set:
{ok, Value} = gen_server:call(
    {feature_flags, 'ff_controller@10.0.0.1'},
    {get, "experiment_X"}
).
ok = gen_server:call(
    {feature_flags, 'ff_controller@10.0.0.1'},
    {set, "experiment_X", {enabled, true}}
).

%% Subscribe to changes via pg:
ok = pg:start_link(ff_changes).
ok = pg:join(ff_changes, subscribers, self()).
%% Now this process receives {flag_changed, Name, Value} when
%% the controller's flag table changes.
```

This is OTP-faithful from the peer's perspective: the
controller looks like any other BEAM node hosting a
`gen_server` named `feature_flags` and participating in a `pg`
scope `ff_changes`.

## Cancellation, shutdown, and failure handling

- **Tokio cancellation**: `gen_server:call` from a peer blocks
  on the BEAM side until the controller replies or the peer-
  side timeout elapses. On the controller side, `handle_call`
  runs to completion within the gen_server task. If the
  controller process panics, the supervisor restarts it
  (RestartIntensity permitting).
- **Peer disconnect mid-call**: if a peer drops while a
  `gen_server:call` is in flight, the Node's per-peer task
  sees the dist `Closed` event and emits a `DOWN` to any local
  monitor. The controller's reply is generated but the send
  fails silently (peer is gone).
- **Graceful shutdown**: `node.run_until_shutdown().await`
  awaits a shutdown signal (SIGTERM by default; configurable).
  Shutdown triggers:
  1. Stop accepting new inbound connections.
  2. Send `EXIT shutdown` to all local processes via the
     supervisor's tree teardown.
  3. Close all peer connections.
  4. Drain EPMD registration.
  5. Return from `run_until_shutdown`.
- **Catastrophic failure**: if the Node's drive task panics,
  the entire tokio runtime sees the panic via the JoinHandle;
  the consumer's `main()` handles it.

## Blocking variant

Same example with the blocking host crates:

```rust
use erly_node_blocking::{Node, NodeConfig};
use erly_genserver_blocking::{GenServer, spawn_genserver};
use erly_supervisor_host_blocking::{SupervisorHost, ...};
use erly_pg_host_blocking::PgHost;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut node = Node::start(config)?;

    let sup = SupervisorHost::with_node(&mut node, ...);
    let ff_pid = sup.start_child(...)?;
    node.register_name(...)?;

    let pg = PgHost::with_node(&mut node, ...)?;
    pg.join(...)?;

    node.run_until_shutdown()
}
```

The blocking variant runs the gen_server's `handle_call`
on a worker thread from the supervisor's thread pool (the
gen_server `CallReply::Defer` pattern, ADR 0023: the worker
channels the `Send` `GenCallEnvelope` + reply back to the
drive thread, which calls `Node::reply_gen_call`). The Node's
single drive thread handles dist I/O; worker threads handle
gen_server callbacks. Latency for a `gen_server:call` from a
peer is one cross-thread channel hop.

## Where to go next

- ADR 0031 -- the host crate family overview.
- `docs/crates/erly-node-tokio.md` (future) -- Node API
  reference.
- `docs/crates/erly-genserver-tokio.md` (future) -- callback
  trait reference and OTP-fidelity notes.
- `docs/crates/erly-supervisor-host-tokio.md` (future)  -- 
  restart strategies, intensity, child specs.
- `docs/crates/erly-pg-host-tokio.md` (future) -- pg scope
  semantics, OTP version pinning.

This walkthrough will be revisited as the host crates land
and the scope-doc references above materialise.
