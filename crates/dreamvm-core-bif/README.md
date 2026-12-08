# dreamvm-core-bif

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

When Erlang code calls a built-in function (BIF) such as `element/2`,
DREAM needs to pass VM terms to the native implementation and deliver its
result to the caller. This crate defines that calling convention and the
registry that connects a BEAM function name and arity to its implementation.

The convention also lets a function raise an Erlang exception or yield work
back to the scheduler.

## Further reading

- [Writing native functions][guide] shows how to expose a Rust function through the SDK.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/native-functions.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
