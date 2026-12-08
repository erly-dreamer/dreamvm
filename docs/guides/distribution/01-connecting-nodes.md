# Connecting nodes

Connect an Erlang shell or IEx to a DREAM worker and verify the connection
by asking the worker for its name. You'll then start a process on that
worker, observe its exit from your shell, and find a service by name.
Each VM with a distribution name is a **node**. From Rust, you can join
the same network with [a named VM](#join-from-rust).

## Call DREAM from a stock shell

You'll need [the DREAM executable](../start/01-install.md) and Erlang/OTP on your
path. For the Elixir version, you'll also need IEx, Elixir's interactive
shell. Start a daemon in an empty working directory so it uses its defaults,
and leave it running. The cookie is a shared secret that authenticates a
peer. Use this example value only for the local exercise.

```sh
dreamvm daemon --name worker@127.0.0.1 --cookie arc-demo --otp-root auto --start kernel
```

In this bare directory there is no release boot script. `--otp-root auto`
finds the OTP libraries through `erl` on your path. `--start kernel` starts
OTP's core services, including the `global` name registry used below.
The remote call to `erlang:node/0` (Elixir's `:erlang.node/0`) works because
the VM implements the function directly. It needs no Elixir application.

The part before `@` names this VM. The part after it tells a peer where to
dial. Here both VMs will run on your machine, so loopback works. Use
`--name` for a long name such as `worker@beam.example.org` or the IP address
above. For short names, use `--sname worker` and let the daemon supply the
short hostname. Use the same name domain on both ends. A dotted host such as
`127.0.0.1` is invalid with `--sname`.

In a second terminal, choose stock Erlang or IEx. Start either shell with
the same cookie as the worker. At the Erlang
prompt, end each expression with a period. The single quotes make the whole
node name an *atom*, Erlang's type for a symbolic name.

```sh
erl -name desk@127.0.0.1 -setcookie arc-demo
```

```erlang
Peer = 'worker@127.0.0.1'.
net_adm:ping(Peer).                        % pong
erpc:call(Peer, erlang, node, [], 5000).   % 'worker@127.0.0.1'
```

The `pong` tells you the two VMs found each other and accepted the cookie.
The second reply tells you more. You asked the remote node to run
`erlang:node()` with no arguments, and the name that came back belongs to
the worker. The last argument gives the call a five-second timeout.

For IEx, use the following command and expressions. Elixir spells a quoted atom with a leading
colon and calls Erlang modules such as `:erpc` directly.

```sh
iex --name notebook@127.0.0.1 --cookie arc-demo
```

```elixir
peer = :"worker@127.0.0.1"
Node.ping(peer)                           # :pong
:erpc.call(peer, :erlang, :node, [], 5000) # :"worker@127.0.0.1"
```

IEx got the same answer using the same distribution protocol. Check which
visible nodes your shell is connected to with `nodes().` in Erlang or
`Node.list()` in IEx.

## From a name to a connection

The Erlang Port Mapper Daemon (EPMD) keeps a directory of node names and
their listening ports. By default DREAM uses the EPMD at `127.0.0.1:4369`
or starts one if needed. The worker registers there. When the Erlang shell
pings it, the shell looks up the worker's port, opens a connection to the
worker, and proves it knows the cookie in a challenge and response. Once
connected, the peers send calls, replies, and process signals directly.

```mermaid
flowchart LR
    W["worker (DREAM)"] -.->|register name and port| E["EPMD"]
    D["desk (Erlang)"] -.->|look up worker port| E
    D <-->|cookie handshake, then calls| W
    I["notebook (IEx)"] <-->|distribution| W
    I <-->|distribution| D
```

The solid edges show a connected three-node mesh. Following any one of
them takes you straight to the peer's listener. That distinction matters
when a firewall lets you look up a name but blocks the port in the answer.

### Keep the cookie in a file

A node that authenticates with the cookie becomes a trusted peer. Plain TCP
carries the application traffic in cleartext. For your own local nodes, you
can omit the explicit cookie options on both ends and start the processes
as the same user. With the default cookie policy, DREAM reads
`~/.erlang.cookie` and creates it if needed. On Unix keep the file readable
only by its owner, for example with mode `0600`.

For a daemon with a mounted secret, point `dreamvm.toml` at the regular
file containing the shared cookie and start the daemon without `--cookie`.

```toml
[node]
cookie_file = "/run/secrets/beam-cookie"
```

The live inspector takes its cookie path on the command line. For example,
after restarting the worker with the home-directory cookie, you can inspect
it over this local TCP connection with
`dreamvm top --node worker@127.0.0.1 --cookie-file "$HOME/.erlang.cookie"`.

## Find a process and observe its lifetime

A node name gets you to a VM, while a **pid** identifies one process running
there. From either shell, start a short-lived process on the worker and watch
it finish; the spawn returns both the pid and a monitor reference so you can
match its exit message.

```erlang
{Pid, Ref} = spawn_monitor(Peer, timer, sleep, [100]).
receive
    {'DOWN', Ref, process, Pid, Reason} -> Reason
after 5000 -> timeout
end.                                       % normal
```

In IEx, the pins (`^`) match the reference and pid you already hold.

```elixir
{pid, ref} = Node.spawn_monitor(peer, :timer, :sleep, [100])
receive do
  {:DOWN, ^ref, :process, ^pid, reason} -> reason
after
  5_000 -> :timeout
end                                        # :normal
```

The process slept on the worker, while the shell on your desk received its
exit reason in its own mailbox. A monitor observes in one direction. A link
with `link(Pid)` in Erlang or `Process.link(pid)` in Elixir lets exit
signals travel in both directions, so an abnormal exit can take down a
linked process unless it traps exits. If the connection
breaks, a remote monitor can report `noconnection` even while its target
continues running.

You can also find a process by the job it does, such as a pool of order workers
paired with one batch coordinator. Start a `pg` scope (a namespace for groups)
on both participating nodes, then run one of the blocks below in your connected
shell to join the worker group and register that shell as the coordinator.

```erlang
{ok, _} = pg:start(orders_scope).
{ok, _} = erpc:call(Peer, pg, start, [orders_scope], 5000).
ok = pg:join(orders_scope, workers, self()).
yes = global:register_name(batch_coordinator, self()).
erpc:call(Peer, pg, get_members, [orders_scope, workers], 5000).
erpc:call(Peer, global, whereis_name, [batch_coordinator], 5000).
```

In IEx the same names are atoms, written with a leading colon.

```elixir
{:ok, _} = :pg.start(:orders_scope)
{:ok, _} = :erpc.call(peer, :pg, :start, [:orders_scope], 5_000)
:ok = :pg.join(:orders_scope, :workers, self())
:yes = :global.register_name(:batch_coordinator, self())
:erpc.call(peer, :pg, :get_members, [:orders_scope, :workers], 5_000)
:erpc.call(peer, :global, :whereis_name, [:batch_coordinator], 5_000)
```

Once membership has propagated, the first lookup returns a list containing
your shell pid. If it's still empty, repeat that lookup. The second returns
the pid under one shared name. Use `pg` when you want a group whose members
can come and go, and `global` when callers need one named process in the
connected cluster. During a partition each side can see a different group
or register the same name. When the nodes reconnect, `pg` updates the group
and `global` resolves conflicting registrations. In an application, supervise
the scope with `pg:start_link(orders_scope)` or `:pg.start_link(:orders_scope)`
so it restarts with the application. If you already run the default scope,
join it with `pg:join(workers, self())` or `:pg.join(:workers, self())`.

## Join from Rust

If both your nodes run Erlang or Elixir, continue with
[TLS and cluster topologies](02-tls-quic-and-topologies.md).

In a Rust binary project, add these dependencies to `Cargo.toml`. Tokio
drives the asynchronous entry point. The `cluster` feature exposes the
node types in `dreamvm::distribution`.

```toml
[dependencies]
dreamvm = { version = "0.1", features = ["cluster"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

With the original `arc-demo` daemon running, put this in `src/main.rs`
and run `cargo run`. The process starts its own node, connects to the
worker, then closes the connection when it stops.

```rust,no_run
use dreamvm::distribution::{NamedNodeConfig, NamedVm};
use dreamvm::prelude::{NodeName, VmConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let name = NodeName::parse("client@127.0.0.1")?;
    let peer = NodeName::parse("worker@127.0.0.1")?;
    let vm = NamedVm::start(VmConfig::new(), NamedNodeConfig::new(name, "arc-demo")).await?;
    if !vm.connect(&peer).await? {
        return Err(format!("could not connect to {peer}").into());
    }
    println!("{} reached {peer}", vm.name());
    vm.stop().await?;
    Ok(())
}
```

When you see `client@127.0.0.1 reached worker@127.0.0.1`, the worker has
accepted a connection from a Rust program. To the other nodes, the client's
identity has exactly the same shape as the one you gave your Erlang shell.

To watch the worker disconnect, insert this before `vm.stop()` and run the
client again. `with_process` gives the monitor a local mailbox. Stop the
worker in its terminal when the client prints the prompt.

```rust,ignore
use dreamvm::prelude::{Delivery, atom};
use std::time::Duration;

vm.node().with_process(async |ctx| -> Result<(), Box<dyn std::error::Error>> {
    let args = [peer.as_atom().clone(), atom("true")];
    let _: bool = ctx.apply("erlang", "monitor_node", &args).await?;
    println!("Stop {peer} now");
    match ctx.recv_timeout::<()>(Duration::from_secs(90)).await? {
        Delivery::NodeDown { node, .. } if node == peer => println!("{node} disconnected"),
        _ => return Err("expected the worker to disconnect".into()),
    }
    Ok(())
}).await??;
```

If you need both ends in a test, `VmCluster` starts the nodes and gives them
a private loopback EPMD. Replace `src/main.rs` with this version and run it
on its own.

```rust
use dreamvm::distribution::{VmCluster, VmClusterConfig};
use dreamvm::prelude::{NodeName, VmConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let desk = NodeName::parse("desk@127.0.0.1")?;
    let worker = NodeName::parse("worker@127.0.0.1")?;
    let config = VmClusterConfig::new("arc-demo")
        .node(desk.clone(), VmConfig::new())
        .node(worker.clone(), VmConfig::new());
    let cluster = VmCluster::start(config).await?;
    let local = cluster.member(&desk).expect("desk is a configured member");
    assert_eq!(local.connected_nodes(), [worker]);
    for (_, outcome) in cluster.stop().await {
        outcome?;
    }
    Ok(())
}
```

The assertion can run as soon as startup returns because `VmCluster` has
already connected every pair. Each VM owns a real listener even though both
run in one Rust process. Try adding a third member and checking for both
peers from the desk, or take the worker to another host with
[TLS and a fixed distribution port](02-tls-quic-and-topologies.md).
