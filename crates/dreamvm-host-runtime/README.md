# dreamvm-host-runtime

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate assembles the VM behind the public Rust SDK. It applies runtime
configuration and starts BEAM code and native Rust processes under the
same VM.

The host also coordinates services that span the VM, including distributed
node startup, logging, crash dumps, and development reloads.

## Further reading

- [Embedding DREAM][guide] shows how to start and stop a VM inside your Rust application.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/start/02-start-from-rust.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
