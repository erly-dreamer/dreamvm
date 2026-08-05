# Acceptance testing

Unit tests check that a function is correct. Acceptance tests check that the
thing you actually ship works: they build a real executable, start it as an OS
process, and drive it from outside.

That distinction matters more for DREAM than for a single-language project,
because most of what can go wrong lives between the parts — supervision
crossing a language boundary, assembly producing an executable missing a
module, distribution behaving differently under a real network.

## What they cover

DREAM's acceptance scenarios verify that Elixir supervisors restart Rust
services correctly, that `GenServer.call/2` crosses the boundary with the same
semantics on both sides, that Rust components can make typed calls into live
BEAM code, and that multi-node distribution behaves under failure.

Because both languages run under the same VM, they also share the scheduler,
mailboxes, and observability surfaces — so these tests are the place where
"shared" gets checked rather than assumed.

## The Tokenboard fixture

[Tokenboard](../../examples/tokenboard/) is the primary fixture: a complete
clustered Phoenix LiveView application backed by native Rust services. It
exercises Elixir supervising native processes, Rust fibers awaiting Elixir
gen-server replies, native work driven by DREAM's timers, and a Rust LiveView
served through the Phoenix stack.

## Running the suite

Prepare the fixture first. This installs toolchains, fetches dependencies, and
compiles the Phoenix application:

```console
just acceptance-fixtures
```

Run one scenario during development. The harness builds a release DREAM
distribution binary, links the application, and runs the scenario serially:

```console
just acceptance-test tokenboard_native_gen_server
```

Add a Rust test-name filter to narrow it further:

```console
just acceptance-test tokenboard_native_gen_call timeout
```

Run everything, including multi-node scenarios and OTP differentials:

```console
just acceptance
```

## Multi-node scenarios

Distributed behaviour — cluster formation, node loss, rolling upgrades — needs
real nodes, so these scenarios start several. The rollout scenario tests a live
upgrade:

```console
just acceptance-tokenboard-rollout
```

It assembles two versions of the executable, starts three nodes on the older
one, kills a node abruptly and restarts it on the newer one, checks that active
LiveView state survived on the remaining nodes, and confirms cross-node PubSub
delivery once the replacement rejoins.

Note that it kills the node rather than stopping it. A graceful shutdown tests
the path you hope for; `SIGKILL` tests the one you get.

## Comparing against stock OTP

Some scenarios are differentials: they run an unchanged Elixir application
against both stock BEAM (with Rustler) and the assembled DREAM executable, and
compare the results.

This is how DREAM's compatibility claims stay honest. A test asserting that
DREAM produces the expected value asserts on what the author believed; a
differential asserts on what OTP actually does. The
[ported-nif example](../../examples/ported-nif/) is the worked version, down to
the edge cases of cooperative cancellation and dirty CPU work.

## Writing your own

For your own application, test the assembled artifact rather than the source:

1. Build the executable with `dreamvm build` from your assembly manifest.
2. Start it as a separate OS process in test setup.
3. Drive it through its external interfaces — HTTP, WebSockets, or distributed
   Erlang RPC.

The `tokenboard_seams` and `tokenboard_native_gen_server` test binaries in this
repository are worth reading as patterns for harness setup and teardown.

## What to read next

- [Test from Rust](testing-from-rust.md) — faster, in-process tests including a
  hermetic cluster.
- [Test from Erlang, Elixir, or Gleam](testing-from-beam.md) — ExUnit, EUnit,
  and Common Test against Rust services.
- [Application assembly](assembly.md) — building the artifact under test.
