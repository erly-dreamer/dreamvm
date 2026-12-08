# dreamvm-core-actor

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

A BEAM process and a native Rust process each have a process identifier
and a mailbox. This crate implements their process records, mailbox
operations, and the timers that wake a waiting process.

It also provides the process and supervision protocols used to run a Rust
service alongside other actors.

## Further reading

- [The process model][guide] shows how to follow a message to the process that owns its mailbox.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/concepts/process-model.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
