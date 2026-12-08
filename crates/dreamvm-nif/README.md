# dreamvm-nif

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

When Rust code receives a BEAM value, this codec reads its fields into
Rust types. In the other direction it writes a Rust value directly into
term storage, so a native callback can return it to its BEAM caller.

The codec supports owned values as well as strings and byte slices that
are borrowed for the duration of a call.

## Further reading

- [Terms and codecs][guide] shows how to choose between owned and borrowed values.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/terms-and-codec.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
