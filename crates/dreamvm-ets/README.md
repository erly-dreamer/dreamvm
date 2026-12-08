# dreamvm-ets

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

Erlang Term Storage (ETS) keeps rows in VM tables outside individual
process heaps. This crate manages named and anonymous tables, enforces
their access modes, and runs match specifications to select rows.

It also handles what happens to a table when its owner exits, including
transfer to a designated heir.

## Further reading

- [Shared state][guide] shows how to choose where shared application data should live.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/actors/05-shared-state.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
