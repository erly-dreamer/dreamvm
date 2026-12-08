# dreamvm-cluster

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

DREAM nodes exchange messages over Erlang distribution. This crate handles
node connections and the wire protocol, with support for TCP, TLS, and
DREAM's QUIC transport.

It also manages connections to the Erlang Port Mapper Daemon (EPMD), so a
node can register its port and peers can find it by name.

## Further reading

- [Distributed clusters][guide] shows how to name two nodes and connect them.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/distribution/01-connecting-nodes.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
