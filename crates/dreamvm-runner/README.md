# dreamvm-runner

Internal runtime crate for DREAM. Application code should depend on [`dreamvm`][sdk] instead.

An application produced by `dreamvm build` needs an entry point when you
copy it to another host. This crate starts the deployed VM, resolves its
runtime configuration, and dispatches the commands compiled into the binary.

Those commands include running the application's entry function, starting
a daemon, and launching Erlang or Elixir tools.

## Further reading

- [Deployment and operations][guide] shows how to operate an assembled executable under a service manager.
- The [DREAM repository][repo] contains the source and the [Apache-2.0 license][license].

[sdk]: https://github.com/erly-dreamer/dreamvm/tree/main/crates/dreamvm
[guide]: https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/operations/deployment.md
[repo]: https://github.com/erly-dreamer/dreamvm
[license]: https://github.com/erly-dreamer/dreamvm/blob/main/LICENSE
