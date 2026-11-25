# Distributed clusters

Distribution lets several VM instances (nodes) behave as one system. Processes
send messages across node boundaries with the same syntax they use locally,
and nodes can monitor each other for failure.

DREAM speaks the Erlang distribution protocol (`erly-dist` and
`dreamvm-cluster`) over pure-Rust TCP, mutual TLS (`rustls`), and multi-stream
QUIC (`quinn`), so both ordinary BEAM libraries (`pg`, `global`, `mnesia`) and
pure-Rust `actors, cluster` builds can join a cluster.

```toml
# Multi-node distributed pure-Rust actors (zero .beam engine, zero C deps over TCP)
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["actors", "cluster"] }
```

**A DREAM node clusters with stock Erlang/OTP nodes**, not only with other
DREAM nodes. That matters for migration: you can introduce a DREAM node into an
existing cluster and move work across gradually, rather than converting
everything at once. The acceptance suite exercises this directly: several
cross-node differentials start a real `erl` node and a DREAM node together and
compare their behaviour, covering ping, aliases, monitors, cross-node exits,
`pg` scopes, and startup ordering.

## Location transparency, and its limits

The reason distribution is worth the trouble is that `send`, `cast`, and `call`
do not change shape when the target is on another node. Code written against a
local process usually works unchanged against a remote one.

The part that is not transparent is failure. A local call fails when the callee
crashes; a remote call additionally fails when the network partitions, when the
remote node dies, or when it is merely slow. This is why every DREAM call takes
an explicit timeout: across a network, "wait until it answers" is not a policy.

## Starting a node

A node needs a name and a cookie:

```console
# Node 1
dreamvm daemon --name n1@127.0.0.1 --cookie mycluster

# Node 2
dreamvm daemon --name n2@127.0.0.1 --cookie mycluster
```

`--name` is the fully-qualified `name@host`. `--cookie` is the shared secret
authenticating the distribution handshake; nodes with different cookies cannot
connect. Without `--cookie`, DREAM uses `~/.erlang.cookie`, creating it if
absent.

An explicitly empty cookie (`-setcookie ""` or `--cookie ""`) is the Erlang
atom `''`. It remains an authentication value: peers with different cookies
cannot connect. Omitting the setting still selects the normal cookie-file
fallback. Rust named-node and local-cluster configurations also preserve an
explicit empty string. Cookie values supplied through configuration,
`DREAM_COOKIE`, or `ERL_COOKIE` preserve the same distinction between an absent
value and an empty value, following the normal configuration precedence.

> **Avoid duplicate `-setcookie` flags:** If `-setcookie` appears more than
> once across `ERL_FLAGS`, `vm.args`, and command-line arguments (even with
> identical values), OTP's `auth:init_setcookie/3` (and DREAM matching it)
> ignores both and silently falls back to `$HOME/.erlang.cookie`, surfacing
> later as `Invalid challenge reply`. Pass `-setcookie` from exactly one
> source.

`erlang:set_cookie/1` changes the default for new incoming and outgoing
handshakes. `erlang:set_cookie/2` sets a peer-specific override. Both accept
the empty cookie atom. Each handshake selects its cookie after identifying
the peer and keeps it through authentication; established connections do not
reauthenticate when the cookie changes.

On a non-distributed node with no auth process, cookie reads return `nocookie`
and `erlang:set_cookie/1,2` raises `error:distribution_not_started`. The setter
stores no cookie and keeps the original `auth:set_cookie/1,2` stack frame.

On a booted node, `auth:get_cookie/{0,1}` and `auth:set_cookie/{1,2}` use the
same default and peer overrides as the `erlang` cookie BIFs. Public setters
accept cookie atoms, including `''`. Restarting the supervised auth child
reloads its original launch selection, so runtime changes are reset. While
that child is absent, cookie queries and new handshakes select `nocookie`;
existing authenticated connections remain established.

The loaded OTP auth process owns its cookie table and serializes these
requests, including during initialization. A handshake waits within its
existing setup deadline. If private raw auth calls install a non-atom cookie,
the next handshake fails instead of falling back to the construction cookie.

The cookie is authentication, not authorization. A node that connects is a peer
with full access, so distribution belongs on a trusted network or behind mutual
TLS, not exposed to the internet with a strong cookie and nothing else.

### From a Rust program

A Rust program that embeds DREAM starts a node with `NamedVm` from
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

`n1` and `n2` above can connect to `n3` as they would to any node. `VmCluster`
starts several connected nodes in one program for tests. The
[embedding reference](../reference/rust-sdk/embedding.md#run-as-a-distributed-node)
covers both.

## Discovery and EPMD

Nodes find each other's ports through EPMD, the Erlang Port Mapper Daemon. By
default DREAM runs in `auto` mode: it uses an existing EPMD if one is reachable
and starts an embedded one otherwise, so a single-host cluster needs no setup.
Use `--epmd-mode embedded` or `external` when your environment requires a
specific arrangement.

Connections are established lazily, when one node first tries to reach another
(by sending to a remote process, or explicitly with `net_adm:ping/1`).

During scripted startup, DREAM advertises its listener when the real
`net_kernel` process registers and requests transport startup. Incoming
handshakes can then progress while the remaining applications start. An EPMD
entry alone does not mean application startup has finished. Use the node's
readiness endpoint when a caller needs the applications to be ready too.

If distribution startup fails during boot, DREAM retains the startup error
and allows pending supervisor reports to run before closing the VM, within
the boot shutdown bound.

## Configure keepalive ticks

On an unnamed node, choose the tick time and intensity when starting
distribution:

```erlang
net_kernel:start('worker@host',
                 #{name_domain => longnames,
                   net_ticktime => 60, net_tickintensity => 10}).
```

The intensity divides the tick time into keepalive intervals, so these values
select six-second intervals. For a named CLI launch, use
`-kernel net_ticktime 60 net_tickintensity 10`. The selected values apply to
incoming and outgoing TCP or TLS connections. Later
`net_kernel:set_net_ticktime/1,2` changes preserve the selected intensity and
round the internal millisecond tick time upward to a whole multiple of the
intensity.

## Choose a remote process scheduler

`spawn_request/5` can bind a child to a one-based scheduler on the destination
node. The target must have the requested scheduler configured, and must have
loaded the worker module:

```erlang
Ref = spawn_request('workers@host', my_worker, run, [],
                    [monitor, {scheduler, 2}]),
receive
    {spawn_reply, Ref, ok, Pid} -> {ok, Pid};
    {spawn_reply, Ref, error, Reason} -> {error, Reason}
after 5000 ->
    timeout
end.
```

The requesting process can run on any scheduler in its node. Its original
owner validates the request and connection before transmission; the process
receives the reply through its own mailbox.

The destination validates the binding against its configured scheduler total.
An invalid target returns `badopt`. Zero leaves the child unbound. A valid
offline target still acknowledges creation; the child starts executing only
when that scheduler is online. The reply therefore confirms creation, rather
than completion of the worker's initialization. The monitor uses the original
request reference and reports the child's eventual exit normally.

## Process groups with `pg`

`pg` maintains named groups of processes across the cluster. A join on one node
propagates to the others, which makes it the usual foundation for pub/sub and
for work distribution across available workers.

```erlang
%% Join the calling process to a group.
pg:join(my_workers, self()).

%% Every member, cluster-wide.
Pids = pg:get_members(my_workers).
```

A Rust process is a member like any other. Its pid joins through OTP's own
`pg`, here from a [`Node`](../reference/rust-sdk/embedding.md) handle:

```rust,ignore
let pid = OwnedTerm::encode(&worker.pid())?;
let ok: Atom = node.eval_blocking(
    "pg",
    "join",
    &[OwnedTerm::from_atom(atom("my_workers")), pid],
    Duration::from_secs(5),
)?;
```

The scope monitors the Rust process and drops it when it exits. A Rust process
that monitors a group receives `{Ref, join | leave, Group, Pids}` as
`Delivery::PgJoin` and `Delivery::PgLeave`.

`pg` is eventually consistent: during a partition each side sees its own
members, and the views merge on reconnect. Treat a member list as a recent
snapshot.

## Global names with `global`

`global` registers a name to exactly one process across the whole cluster.

```erlang
%% Register a cluster-wide singleton.
global:register_name(my_singleton, self()).

%% Send to it by name from any node.
global:send(my_singleton, {hello, cluster}).
```

`global` chooses consistency where `pg` chooses availability: it takes locks to
keep a name unique, and if two partitions each register the same name, it
resolves the conflict when they reconnect, meaning one of those processes
loses. Design for that outcome rather than assuming it cannot happen.

## Distributed applications (`kernel.distributed`)

DREAM supports OTP distributed application placement configured through
`kernel`'s `distributed`, `sync_nodes_mandatory`, `sync_nodes_optional`, and
`sync_nodes_timeout` parameters via `dreamvm_dist_ac`:

- **Supported behavior:** ordered primary and standby node lists, startup
  `sync_nodes_*` barriers, `global:trans` `sync_dacs` join handshakes,
  automatic failover on `nodedown`, and explicit `application:takeover/2`.
- **Current limits:** equal-preference `{N1, N2}` weight tie-break tuples are
  flattened to positional order, and `application:permit/2`
  (`permit_application` / `permit_only_loaded_application`) is not yet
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

Note for cluster operators: when `[node] seed_nodes` is configured on
`dreamvm daemon`, the daemon's background reconnect loop periodically re-dials
live peers after a manual `erlang:disconnect_node/1`.

## Verified cluster behaviour

The acceptance suite exercises clustered scenarios:

- **Phoenix LiveView across nodes:** three DREAM nodes forming a mutual-TLS
  cluster, serving LiveView with PubSub and Presence.
- **Node loss:** a node killed with `SIGKILL`, with survivors staying up and
  continuing to serve.
- **Rolling reloads:** native code rolled out across the cluster while
  sessions stay active.
- **Distributed storage:** `global` names and `mnesia` converging after
  partitions and node churn.

[What works end-to-end today](../reference/what-works.md) names the test behind each.

## What to read next

- [Trust and isolation boundaries](../concepts/trust-and-isolation.md): what
  the cookie does and does not protect.
- [Deployment](deployment.md): running the nodes you are clustering, and the
  [deployment reference](../reference/operations/deployment.md) for `systemd` and Kubernetes.
- [Diagnostic runbook](../reference/operations/diagnostics.md): when a node will not join,
  or cross-node messages do not arrive.
- [Phoenix and LiveView](phoenix-liveview.md): the fullest clustered example.
- [Observability](observability.md): watching a cluster in production.
- [Test from Rust](testing-from-rust.md): a hermetic in-process cluster with
  deterministic node failure and network faults.
