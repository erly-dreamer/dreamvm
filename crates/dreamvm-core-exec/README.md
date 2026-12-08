# dreamvm-core-exec

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

DREAM's interpreter steps through the instructions of a loaded BEAM module.
Its scheduler gives runnable BEAM and Rust processes turns, routes messages
between them, and wakes processes waiting on timers.

The simulator can drive the scheduler with deterministic choices to replay
the order in which those turns ran.

## Further reading

- [Deterministic simulation][guide] shows how to replay a process interaction in a test.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/testing-and-sim/02-deterministic-simulation.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
