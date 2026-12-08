# dreamvm-bif-macro

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

The `#[bif]` attribute registers a Rust function as a built-in function
(BIF) that BEAM code can call by module, function name, and arity.
The macro generates registration information when the native crate is
compiled so the runtime can find the callback in the linked executable.

The typed form also generates the adapter between BEAM arguments and the
Rust function's signature.

## Further reading

- [Calling Rust from BEAM][guide] shows how to define and call a native function from your application.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/polyglot/01-rust-bifs-for-beam.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
