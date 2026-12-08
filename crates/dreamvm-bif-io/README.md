# dreamvm-bif-io

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

An Erlang file read or TCP send eventually needs an implementation that
can reach the host. This crate implements built-in functions for file
access and networking, including the primitives behind OTP sockets.

It also supplies Erlang port drivers and the host measurements consumed by
OTP's operating system monitor.

## Further reading

- [BEAM compatibility matrix][guide] shows how to check support for the OTP interfaces your application uses.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/beam-compat-matrix.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
