# dreamvm-embedded-bundles

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate packages the pinned Erlang/OTP and Elixir libraries into
read-only runtime archives at build time. An executable built with these
bundles can load the libraries without an installation on the target host.

It records archive digests and shares the parsed archive directory across
VM boots within the same process.

## Further reading

- [Application assembly][guide] shows how to package a runtime and an application's own assets together.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/build-and-ops/01-single-binary-and-snapshots.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
