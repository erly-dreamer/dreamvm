# dreamvm-core-code

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

The loader turns a compiled `.beam` module into the instructions and
metadata used by DREAM's interpreter and native compiler. Its code server
keeps track of module generations and the functions each one exports.

When a module has an `on_load` callback, the code server stages the new
generation while that callback runs.

## Further reading

- [Development and hot reload][guide] shows how to load a change into a running application.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/polyglot/06-dev-reload-lints-and-specs.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
