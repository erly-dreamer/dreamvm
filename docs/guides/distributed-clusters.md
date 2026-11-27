# Distributed clusters

Distribution lets several VM instances (nodes) behave as one system. Processes
send messages across node boundaries with the same syntax they use locally,
and nodes can monitor each other for failure.

DREAM speaks the Erlang distribution protocol (`erly-dist` and
`dreamvm-cluster`) over pure-Rust TCP, mutual TLS (`rustls`), and multi-stream
QUIC (`quinn`), so both ordinary BEAM libraries (`pg`, `global`, `mnesia`) and
`actors, cluster` Rust builds can join a cluster.

```toml
# Multi-node distributed Rust actors over TCP Erlang distribution
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors", "cluster"] }
```

**A DREAM node clusters with stock Erlang/OTP nodes**, not only with other
DREAM nodes. You can introduce a DREAM node into an existing cluster and move
work across gradually rather than converting everything at once. Cross-node
differentials start a real `erl` node and a DREAM node together to verify
ping, aliases, monitors, cross-node exits, `pg` scopes, and startup ordering.

See [the distributed cluster and grains example](../../examples/11-distributed-cluster-and-grains/README.md)
for a runnable 3-node cluster with live grain migration, quorum leases, and
partition recovery.

## Location transparency and its limits

`send`, `cast`, and `call` keep the same shape when the target lives on another
node, so code written against a local process usually works unchanged against a
remote one.

Failure modes do change across a network. A local call fails when the callee
crashes; a remote call also fails when the network partitions, when the remote
node dies, or when delivery stalls. Every DREAM call takes an explicit timeout
for this reason.

## Starting a node

A node needs a name and a cookie:

```console
# Node 1
dreamvm daemon --name n1@127.0.0.1 --cookie mycluster

# Node 2
dreamvm daemon --name n2@127.0.0.1 --cookie mycluster
```

`--name` sets the fully qualified `name@host`. `--cookie` sets the shared
secret authenticating the distribution handshake; nodes with different cookies
cannot connect. Without `--cookie` (or `DREAMVM_COOKIE` / `ERL_COOKIE`), DREAM
reads `$HOME/.erlang.cookie`, creating it if absent. Passing an explicit empty
string (`--cookie ""` or `DREAMVM_COOKIE=""`) selects the empty cookie atom
`''` rather than falling back to the cookie file.

> **Avoid duplicate `-setcookie` flags:** If `-setcookie` appears more than
> once across `ERL_FLAGS`, `vm.args`, and command-line arguments, OTP's
> `auth:init_setcookie/3` (and DREAM matching it) ignores both and falls back
> to `$HOME/.erlang.cookie`. Pass `-setcookie` from one source.

Runtime cookie updates (`erlang:set_cookie/1,2` and `auth:set_cookie/1,2`)
apply to new handshakes without reauthenticating established links. See the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md) for full `auth`
and non-distributed edge-case semantics.

The cookie is peer authentication, not fine-grained authorization. Any node
that completes the handshake becomes a trusted peer, so run distribution on a
private network or behind mutual TLS.

### From a Rust program

A Rust program embedding DREAM joins a cluster with `NamedVm` from
`dreamvm::distribution`:

```rust,no_run
use dreamvm::distribution::{NamedNodeConfig, NamedVm};
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = NamedVm::start_blocking(
        VmConfig::new(),
        NamedNodeConfig::new(NodeName::parse("n3@127.0.0.1")?, "mycluster"),
    )?;
    println!("{} is up", vm.name());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

`n1` and `n2` connect to `n3` like any other Erlang node. `VmCluster` starts
several connected nodes in one program for multi-node workloads and tests. See
the [embedding reference](../reference/rust-sdk/embedding.md#run-as-a-distributed-node)
for `NamedVm`, `VmCluster`, `TlsVerifyMode`, and `DistNodeError`.

## Discovery, EPMD, and keepalive ticks

Nodes find each other's distribution ports through EPMD (the Erlang Port Mapper
Daemon). By default DREAM runs in `auto` mode: it uses an existing EPMD if one
is reachable and starts an embedded one otherwise, so a single-host cluster
works without extra daemons. Use `--epmd-mode embedded` or `external` when your
deployment requires a fixed topology.

Connections open lazily when one node first contacts another (for example by
sending to a remote pid or calling `net_adm:ping/1`). During daemon startup,
EPMD registration happens as soon as `net_kernel` opens its listener, before
application startup completes; use the `/readyz` probe when orchestrators need
applications to be ready before sending traffic.

Configure keepalive timing via `net_kernel:start/2` or `-kernel net_ticktime`
and `net_tickintensity`:

```erlang
net_kernel:start('worker@host',
                 #{name_domain => longnames,
                   net_ticktime => 60, net_tickintensity => 10}).
```

Remote spawning supports `spawn_request/5` (including `{scheduler, N}` binding
and monitors); see the [BEAM compatibility matrix](../reference/beam-compat-matrix.md)
for exact scheduler-binding and error-option details.

## Process groups with `pg`

`pg` maintains named groups of processes across the cluster. On both OTP and
DREAM, the default `pg` scope is not started automatically (`whereis(pg)` is
`undefined` until started), so start `pg` on each participating node (usually
under your application supervisor as `{pg, {pg, start_link, []}}`, or directly
with `pg:start_link/0`) before calling `pg:join/2`:

```erlang
%% Start the default pg scope on each participating node (or supervise it).
{ok, _PgPid} = pg:start_link(),

%% Join the calling process to a group.
ok = pg:join(my_workers, self()),

%% Every member, cluster-wide.
Pids = pg:get_members(my_workers).
```

Once the `pg` scope is running on the node, a Rust process joins with its pid
through `Node::eval`:

```rust,ignore
let pid = OwnedTerm::encode(&worker.pid())?;
let ok: Atom = node.eval_blocking(
    "pg",
    "join",
    &[OwnedTerm::from_atom(atom("my_workers")), pid],
    Duration::from_secs(5),
)?;
```

`pg` monitors the Rust process and removes it when it exits. A Rust process
monitoring a group receives join and leave notifications as `Delivery::PgJoin`
and `Delivery::PgLeave`. Because `pg` is eventually consistent, treat a member
list as a recent snapshot during partitions.

## Global names with `global`

`global` registers a name to one process across the cluster:

```erlang
%% Register a cluster-wide singleton.
global:register_name(my_singleton, self()).

%% Send to it by name from any node.
global:send(my_singleton, {hello, cluster}).
```

Where `pg` favors availability, `global` favors uniqueness using cluster-wide
locks. If two sides of a network partition both register the same name,
`global` resolves the conflict on reconnect by unregistering one side.

## Distributed applications (`kernel.distributed`)

DREAM supports OTP distributed application placement configured through
`kernel`'s `distributed`, `sync_nodes_mandatory`, `sync_nodes_optional`, and
`sync_nodes_timeout` parameters via `dreamvm_dist_ac`:

- **Supported behavior:** ordered primary and standby node lists, startup
  `sync_nodes_*` barriers, `global:trans` `sync_dacs` join handshakes,
  automatic failover on `nodedown`, and explicit `application:takeover/2`.
- **Current limits:** equal-preference `{N1, N2}` weight tie-break tuples are
  flattened to positional order, and `application:permit/2` is not yet
  supported.
- **Partition heal matches OTP:** `dreamvm_dist_ac` ignores `{nodeup, _}`
  (matching OTP's `dist_ac`), so a rejoining primary does not automatically
  reclaim a failed-over application; call `application:takeover/2` explicitly
  when ready to hand back.

## Distributed Mnesia

Unmodified OTP `mnesia.beam` runs on DREAM over DREAM's ETS, `dets`,
`disk_log`, file, and distribution subsystems. Single-node and multi-node
clusters support `ram_copies`, `disc_copies`, `disc_only_copies`,
transactions, locks, QLC queries, `mnesia:add_table_copy/3`,
`mnesia:set_master_nodes/1,2`, `mnesia_frag` with multi-node `node_pool`, and
partition/heal recovery.

When `[node] seed_nodes` is configured on `dreamvm daemon`, the daemon's
background reconnect loop periodically re-dials live peers after a manual
`erlang:disconnect_node/1`.

## Verified cluster scenarios

The acceptance suite tests three-node mutual-TLS Phoenix LiveView clusters
(PubSub and Presence), `SIGKILL` node loss with surviving peers continuing to
serve, rolling reloads across active sessions, and `global`/`mnesia`
convergence after partitions. See [DREAM features](../features.md) for the
capability overview.

## What to read next

- [Distributed cluster and grains example](../../examples/11-distributed-cluster-and-grains/README.md):
  3-node pure-Rust cluster with live grain migration and failover.
- [Trust and isolation boundaries](../concepts/trust-and-isolation.md): what
  the cookie does and does not protect.
- [Deployment reference](../reference/operations/deployment.md): running
  clustered daemons under `systemd` and Kubernetes.
- [Diagnostic runbook](../reference/operations/diagnostics.md): troubleshooting
  cluster discovery and cross-node delivery.
- [Deterministic simulation](deterministic-simulation.md) and
  [Test from Rust](testing-from-rust.md): testing partitions and node failures
  deterministically in-process.
