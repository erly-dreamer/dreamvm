# dreamvm-fiber

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

A Rust process can run on a fiber, a coroutine with its own stack.
When the process waits for a message or sleeps, DREAM can park that stack
and give its scheduler thread to another runnable process.

The fiber resumes on the same scheduler shard with its local variables
still available.

## Further reading

- [Process homes][guide] shows how to choose how a Rust process runs and waits.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/actors/04-process-homes.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
