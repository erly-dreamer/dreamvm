# dreamvm-bif-stdlib

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate supplies native implementations of Erlang standard library
operations, including functions on lists, maps, binaries, and Unicode
text. Loaded BEAM modules call them using their ordinary Erlang names.

It also implements operations that work on specialized data, such as
regular expression matching and zlib compression.

## Further reading

- [BEAM compatibility][guide] describes how DREAM runs code written against OTP.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/concepts/beam-compatibility.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
