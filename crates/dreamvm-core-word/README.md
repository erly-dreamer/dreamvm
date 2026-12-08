# dreamvm-core-word

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

DREAM represents each Erlang value with a tagged, 64-bit word. Small values
fit in the word itself, while a value such as a tuple needs an address
describing where its contents live.

This crate also maintains atom and node identity tables so the VM can
recognize the same name or remote node across many terms.

## Further reading

- [Working with messages and terms][guide] shows how to choose a Rust representation for an Erlang value.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/actors/02-messages-terms-and-codecs.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
