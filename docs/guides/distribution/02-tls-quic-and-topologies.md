# TLS, QUIC, and cluster topologies

To connect workers across containers, give each one a node name, a reachable
port, and credentials its peers can verify. You'll choose between TLS over
TCP and QUIC, configure how callers find the port, and trace a failed
connection from the DNS lookup through authentication.

## Put the name on the certificate

For TLS over TCP, give each node a certificate chain, its matching private
key, and the CA bundle it uses to verify peers. With mutual TLS (mTLS),
either node can initiate a connection, so issue certificates usable for
both client and server authentication. All nodes still need the distribution
cookie. For a daemon, mount the files at the paths you configure in
`dreamvm.toml`.

```toml
[node]
name = "worker@worker-0.beam.internal"
transport = "tls"
cookie_file = "/run/secrets/beam-cookie"

[node.tls]
cert = "/run/secrets/node-chain.pem"
key = "/run/secrets/node-key.pem"
ca = "/run/secrets/cluster-ca.pem"
verify = "mutual"
```

You can inspect the leaf certificate before you start the worker.

```sh
openssl x509 -in /run/secrets/node-chain.pem -noout -ext subjectAltName
```

For this node, look for `DNS:worker-0.beam.internal`, a **Subject Alternative
Name** (SAN) that ties the host you'll dial to the certificate the worker
presents. If you dial an IP literal instead, the certificate needs a matching
IP SAN. DREAM's node-name check compares DNS names exactly
apart from case, so a wildcard won't cover a pod name. A DNS or IP SAN also
takes precedence over the certificate's common name.

For an embedded node, pass the same three paths to `NodeTlsConfig` and
attach it to the `NamedNodeConfig` you pass to `NamedVm::start`. The
`dreamvm` dependency from [Connecting nodes](01-connecting-nodes.md#join-from-rust)
includes `tls` through its default features.

```rust
use dreamvm::distribution::{NamedNodeConfig, NodeTlsConfig, TlsVerifyMode};

fn with_cluster_tls(node: NamedNodeConfig) -> NamedNodeConfig {
    let tls = NodeTlsConfig::mutual_auth(
        "/run/secrets/node-chain.pem",
        "/run/secrets/node-key.pem",
        "/run/secrets/cluster-ca.pem",
    );
    assert_eq!(tls.mode(), TlsVerifyMode::MutualAuth);
    node.tls(tls)
}
```

`NodeTlsConfig::server_auth` selects `TlsVerifyMode::ServerAuth` when only
the accepting node needs to present a certificate. In either mode the
initiator verifies the server. When connecting to stock OTP over TLS,
put the OTP peer's client and server certificate and trust settings in an
SSL distribution options file. On `erl`, pass
`-proto_dist inet_tls -ssl_dist_optfile /run/secrets/ssl_dist.conf`.
On `iex`, pass both flags through
`--erl "-proto_dist inet_tls -ssl_dist_optfile /run/secrets/ssl_dist.conf"`.

### Carry distribution over QUIC

Between QUIC-capable DREAM peers, you can carry distribution over UDP with
TLS 1.3. Configure both endpoints in Rust. The `dreamvm.toml` parser
accepts `transport = "quic"` under `[node]`, but the daemon starts a TCP
listener (with TLS when credentials are configured). To start a QUIC
listener, enable the transport in the Rust program's `Cargo.toml`.

```toml
[dependencies]
dreamvm = { version = "0.1", features = ["cluster", "quic"] }
```

Given the same credentials, replace the TCP/TLS builder call on **both**
peers with the QUIC builder. The QUIC configuration owns its TLS settings,
so choose one transport when building the node.

```rust
# #[cfg(feature = "quic")]
# mod quic {
use dreamvm::distribution::{NamedNodeConfig, NodeQuicConfig, NodeTlsConfig};

fn with_cluster_quic(node: NamedNodeConfig, tls: NodeTlsConfig) -> NamedNodeConfig {
    node.quic(NodeQuicConfig::new(tls))
}
# }
# fn main() {}
```

To give an embedded node a fixed port, pass its bind address to
`NamedNodeConfig::listen`, for example `node.listen("0.0.0.0:9100".parse()?)`.
Allow UDP on that port for this pair. An ordinary `erl` or
`iex` TCP listener speaks a different transport. For a mixed DREAM and stock
OTP cluster, TLS over TCP gives both ends a common wire protocol.

## Choose where peers look up a port

With EPMD, a caller makes two connections. It asks a registry for a port
over TCP, then connects to the named host on that port. The daemon defaults
to an OS-assigned distribution port. For a firewall rule you can write down
in advance, start it with `--listen-port 9100`. That fixes the listener
while keeping the EPMD lookup.

| Daemon option | Where registration happens |
| --- | --- |
| `--epmd-mode auto` | Reuse the registry at the configured address. If none answers, host one on its port. This is the default. |
| `--epmd-mode embedded` | Host a registry on the configured port on all interfaces in that address family. |
| `--epmd-mode external` | Register with a separately managed registry. It must be reachable when the node registers. |
| `--epmd-mode private` | Host a registry bound to exactly the configured address. Choose a loopback address for a host-local registry. |
| `--epmd-mode none` | Omit the standard EPMD registrar at boot. Use this when your distribution setup supplies its own registration and lookup. |

The default registry address is `127.0.0.1:4369`. Set `--epmd-address` to a
numeric IP and port if it lives elsewhere. A `NamedVm` or a CLI probe looks
up a peer in its configured registry. A daemon running OTP's kernel delegates
lookup to the kernel's EPMD module, which normally queries the peer's host.
For TCP/TLS deployments using EPMD, allow callers to reach both the registry
they query and the distribution listeners. In Rust, `NamedNodeConfig::epmd` takes an
`EpmdStrategy` (`Auto`, `Embedded`, `External`, or `Private`) and a socket
address.

## Run containers without opening port 4369

For a DREAM-only deployment with a known port, give each daemon
`ERL_DIST_PORT=9100` and leave the EPMD mode at its default. This sets the
local listener **and** tells the daemon to dial other nodes on 9100. Each
peer needs its own reachable address at that port, and none needs a registry
listening on 4369.

In Kubernetes, a StatefulSet and a headless Service give each pod its own
DNS name. Suppose your Service is `beam` in the `default` namespace, your
cluster domain is `cluster.local`, and the pod names are `worker-0` and
`worker-1`. Keep the cookie and TLS settings from above, remove the
single-node `name`, and add a static seed list under the existing `[node]`
table.

```toml
seed_nodes = [
  "worker@worker-0.beam.default.svc.cluster.local",
  "worker@worker-1.beam.default.svc.cluster.local",
]
```

Issue each pod's certificate for its own full DNS name. With `POD_NAME` set
to the pod's name, start the daemon in each container from the directory
containing that manifest.

```sh
ERL_DIST_PORT=9100 dreamvm daemon \
  --name "worker@${POD_NAME}.beam.default.svc.cluster.local"
```

The seed list tells the daemon **whom** to call. DNS tells it **where** that
particular pod lives today. The daemon skips itself and retries disconnected
seeds, so either worker can start first. Set `clusterIP: None` on the
Service and use `publishNotReadyAddresses: true` if boot waits for peers.
That allows a starting pod to resolve its neighbour before either pod passes
its readiness check. Permit pod-to-pod TCP on 9100 for this TLS deployment.

On a private Docker network, give each container a distinct DNS alias such
as `worker-0.beam.internal`. Use those aliases in the node names, seed list,
and certificates, and allow connections on the container port. A shared
load-balanced name can send a caller to a different worker on its next
connection. A per-container name keeps the requested identity and its
listener together.

Seed discovery is distinct from membership gossip. The ordinary full mesh
connects peers directly. DREAM's optional hub-tier topology uses configured
core nodes as uplinks for workers and exchanges membership over those
connections. Gossip needs an initial connection too. For a deployment with
a changing seed list, have the discovery service supply complete
`name@host` identities.

## See a connection go down

In the Erlang shell or IEx session from [Connecting nodes](01-connecting-nodes.md),
subscribe to node changes, then stop the worker in its terminal. Use the
peer name you bound when you connected. Either shell waits up to 90
seconds for that particular connection to close.

```erlang
ok = net_kernel:monitor_nodes(true).
receive
    {nodedown, Peer} -> disconnected
after 90000 -> timeout
end.
```

The IEx pattern pins the name so another node going down won't match.

```elixir
:ok = :net_kernel.monitor_nodes(true)
receive do
  {:nodedown, ^peer} -> :disconnected
after
  90_000 -> :timeout
end
```

When the shell returns `disconnected` or `:disconnected`, it lost its connection
to the worker. A clean socket close can report that immediately. If a
network partition silently drops packets, keepalive ticks let the desk
detect a peer that has stopped answering. The worker may still be serving
other peers on its side of the partition.

The default `net_ticktime` is 60 seconds, with four tick intervals per
period. Keep the setting consistent across peers. Read it in seconds with
`net_kernel:get_net_ticktime()` in Erlang or `:net_kernel.get_net_ticktime()`
in IEx. A daemon can set it at startup with the trailing Erlang arguments
`-- -kernel net_ticktime 60`. When embedding, use
`NamedNodeConfig::net_ticktime` with a Rust `Duration`.

For an observer that shouldn't appear in the normal mesh, use
`node.hidden(true)` on a `NamedNodeConfig` in Rust or the trailing Erlang argument
`-hidden` after the daemon's option delimiter. Start a local observer
in its own terminal.

```sh
dreamvm daemon --name observer@127.0.0.1 --cookie arc-demo --otp-root auto --start kernel -- -hidden
```

A connected peer can see the observer with `nodes(hidden)` in Erlang or
`Node.list(:hidden)` in IEx.
Use `nodes()` or `Node.list()` for visible peers. A hidden connection still
needs the same transport and authentication.

## Trace a failed connection

For the local plaintext, EPMD-based worker from [Connect two nodes](01-connecting-nodes.md), try a probe
from a new terminal.

```console
$ dreamvm cluster ping worker@127.0.0.1 --cookie arc-demo
pong
```

The probe joined as a hidden node, authenticated, and disconnected. For a
TLS, QUIC, or fixed-port deployment, run the check from a peer configured
with that deployment's transport and discovery settings.

| What you see | What to check from the calling node |
| --- | --- |
| The host won't resolve | Start with the exact text after `@`. For a pod, look up its individual DNS record from a sibling pod. For a hostname on DREAM's default dial path, check for an IPv4 address. |
| The host resolves but the name lookup fails | In EPMD mode, check the configured registry and whether the worker registered its name there. In fixed-port mode, check `ERL_DIST_PORT` on both daemons. |
| The registry answers but the listener times out | Check ingress and egress for the returned port, or the agreed fixed port. Match TCP for plain distribution or TLS, and UDP for QUIC. |
| The listener answers but authentication fails | Match transports, compare the dialled host with the certificate SAN, and check the trust roots on both sides. Then check that both nodes read the intended cookie file with owner-only permissions. |
| The node connects but a call fails | Repeat the [remote call from Erlang or IEx](01-connecting-nodes.md#call-dream-from-a-stock-shell). If the worker returns its name, inspect the target module or registered process and the call timeout. |

Try the same remote call from each worker. Once each returns the other's
node name, you've checked discovery, transport, authentication, and a reply
in both directions. You can now watch what happens to your own service
when you stop one peer and bring it back.
