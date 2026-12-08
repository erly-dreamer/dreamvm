# dreamvm-embedded-bundles

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate packages the pinned Erlang/OTP and Elixir libraries into
read-only runtime archives at build time. An executable built with these
bundles can load the libraries without an installation on the target host.

It records archive digests and shares the parsed archive directory across
VM boots within the same process.

## Build from crates.io

The default build needs only the Rust toolchain. Enable `embedded-otp` to
pack Erlang/OTP, or `embedded-elixir` to pack both Erlang/OTP and Elixir.
Install the versions pinned for the DREAM release you're building and set
`DREAMVM_EMBED_OTP_ROOT` and, for Elixir, `DREAMVM_EMBED_ELIXIR_ROOT` to their
installation directories. The Elixir installation must include `elixirc`.

The Cargo package contains the licenses, Elixir wrapper sources, and
release pins needed to build outside the DREAM checkout. You can also use
prepacked DREAM bundles by setting `DREAMVM_EMBED_OTP_ARCHIVE` and, when
embedding Elixir, `DREAMVM_EMBED_ELIXIR_ARCHIVE`.

## Further reading

- [Application assembly][guide] shows how to package a runtime and an application's own assets together.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/build-and-ops/01-single-binary-and-snapshots.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
