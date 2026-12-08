# dreamvm-core-heap

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

Each BEAM process has a heap for values such as lists, tuples, and maps.
This crate allocates those values and moves live data during garbage
collection while keeping references between terms intact.

It also manages binary storage that a term can reference outside the
process heap.

## Further reading

- [Ownership and lifetime][guide] explains which values a process owns and which it can share.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/concepts/ownership-and-lifetime.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
