# Distribution

A process on a DREAM node can receive a message from an Erlang shell on
another machine. All the sender needs is the process address and a connection
to its node. You can try that connection on your laptop before deciding how
your servers will find and authenticate each other.

- [Connecting nodes](01-connecting-nodes.md) starts with a stock Erlang or
  Elixir shell calling a DREAM daemon. Follow the node name through EPMD and
  the cookie handshake, find processes with `pg` and `global`, then make the
  same connection from Rust with `NamedVm` or build a local mesh with `VmCluster`.
- [TLS, QUIC, and cluster topologies](02-tls-quic-and-topologies.md) follows
  the connection onto a private network. Choose a transport and certificate,
  give each container a reachable name and port, and work out where a failed
  connection stopped.

If you need to address a worker by a durable key even after it moves to
another node, continue with [multi-node grains and live migration](../durable-grains.md#multi-node-clusters-and-live-migration).
