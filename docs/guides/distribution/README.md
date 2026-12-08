# Distribution

Connect an Erlang shell, IEx (interactive Elixir shell), or a Rust program to a DREAM worker and ask
it to run a function on your behalf. Once the call works on your laptop,
you can give each deployed worker a reachable name, secure the connection,
and trace a failed call back to the step that stopped it.

- [Connecting nodes](01-connecting-nodes.md) starts with a stock Erlang or
  Elixir shell calling a DREAM daemon. Follow the node name through EPMD
  (node port registry) and the cookie handshake, find processes with `pg`
  (process group membership) and `global` (cluster name registry), then make the
  same connection from Rust with `NamedVm` or build a local mesh with `VmCluster`.
- [TLS, QUIC, and cluster topologies](02-tls-quic-and-topologies.md) follows
  the connection onto a private network. Choose a transport and certificate,
  give each container a reachable name and port, and work out where a failed
  connection stopped.

If you need to address a worker by a durable key even after it moves to
another node, continue with [multi-node grains and live migration](../durable-grains.md#multi-node-clusters-and-live-migration).
