# dreamvm-alloc

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

This crate tracks live requested bytes according to where an allocation
originated. For example, a Rust process can release an allocation on a
different thread and the charge still comes off the original account.

DREAM uses this accounting for native process diagnostics and can also
collect totals by VM and allocation category.

## Further reading

- [Operator observability][guide] shows how to inspect memory use in a running node.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/operations/observability.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
