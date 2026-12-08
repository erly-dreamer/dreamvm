# dreamvm-nif-derive

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

These procedural macros generate code for Rust types that cross the BEAM
boundary. For example, deriving `Encode` and `Decode` on a Rust struct
generates the conversions used when sending or receiving its fields.

The crate also generates typed request bindings, native resource
registrations, and imports of BEAM functions.

## Further reading

- [Messages and terms][guide] shows how to define the shape of a message shared by Rust and BEAM code.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/actors/02-messages-terms-and-codecs.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
