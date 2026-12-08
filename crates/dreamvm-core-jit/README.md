# dreamvm-core-jit

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

DREAM's native compiler uses Cranelift to translate BEAM instructions into
machine code. It can compile a hot function while a process runs or emit
object code ahead of time for the linker.

The runtime side lets the scheduler enter compiled code, including code
linked into an application executable at build time.

## Further reading

- [Application assembly][guide] shows how to choose a code generation mode for your deployment host.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/build-and-ops/02-codegen-shaking-and-cross-builds.md#choose-when-functions-become-native-code
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
