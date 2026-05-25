# 0032: Naming convention (adapter-suffix everywhere)

Status: Proposed
Date: 2026-05-24

## Context

The workspace currently uses several naming conventions that
have grown organically:

- Adapter tier: `rizer-erldist-blocking` (sync). The tokio
  sibling is planned as `rizer-erldist-tokio`.
- Pool tier: `rizer-dist-pool` (sync, unsuffixed). The tokio
  sibling is named `rizer-dist-pool-tokio` in scope docs.
- Live client tier: `rizer-cluster-live`,
  `rizer-supervisor-live`, etc. The "live" word distinguished
  from sans-io codec siblings (where they existed).
- Codec tier (post-ADR-0017): `rizer-supervisor`, `rizer-pg`,
  etc. No suffix.
- Node tier: `rizer-node` (sync, unsuffixed). The tokio sibling
  is named `rizer-node-tokio` in scope docs.

This mixes three patterns:

1. Sync-is-default, async-is-suffixed (`rizer-dist-pool` +
   `rizer-dist-pool-tokio`).
2. Both-are-suffixed (`rizer-erldist-blocking` +
   `rizer-erldist-tokio`).
3. Domain-suffix-meaning-sync (`rizer-cluster-live`).

ADR 0028 introduces tokio support across the workspace and
substantially increases the number of paired crates. ADR 0029
makes the triplet (codec + sync client + async client) the
canonical capability shape. A unified naming convention is
needed.

## Decision

### The rule

Every crate uses one of these suffix patterns:

- **No suffix**: sans-io. Foundation crates, protocol crates,
  capability codecs. `rizer-erldist`, `rizer-supervisor`,
  `rizer-pg`. The default is "I have no runtime; I am pure
  state / type machinery."
- **`-blocking`**: blocking runtime. `rizer-erldist-blocking`,
  `rizer-supervisor-blocking`, `rizer-dist-pool-blocking`,
  `rizer-node-blocking`.
- **`-tokio`**: tokio runtime. `rizer-erldist-tokio`,
  `rizer-supervisor-tokio`, `rizer-dist-pool-tokio`,
  `rizer-node-tokio`.
- **`-host`**: local protocol participation (peers call us).
  Always combined with a runtime suffix:
  `rizer-pg-host-blocking`, `rizer-pg-host-tokio`. The `-host`
  suffix precedes the runtime suffix.

No `-server` carve-out applies even for capabilities whose
OTP-side name uses "_server" (`erpc_server`, `io_server`,
`code_server`). They are still named `rizer-erpc-host`,
`rizer-io-host`, `rizer-code-host`. OTP's internal module-name
suffix does not leak into our crate naming; the workspace
convention is one rule, one suffix family. See "Alternatives
considered" for the trade-off.

### Rationale

- **Mechanical predictability**: a consumer who sees `rizer-X`
  knows it's sans-io. A consumer who sees `rizer-X-tokio`
  knows it's the tokio client. The convention is deducible
  without a reference table.
- **Symmetry**: pool, client, node, and adapter tiers all use
  the same `-blocking` / `-tokio` suffix. One convention for
  the whole workspace.
- **Sync is not default**: the Rust ecosystem norm increasingly
  treats async as default (`reqwest`, `mongodb`, `sqlx`); we
  could have followed that pattern. We chose the opposite for
  one reason: the codec is the most-used artifact in the BYO-
  scheduler case (pattern F), and giving it the unsuffixed
  name (`rizer-X`) acknowledges that it is the runtime-neutral
  default. The blocking and tokio variants are runtime-
  specific clients.
- **`-live` is retired**: the word "live" added nothing once
  `-blocking` and `-tokio` were available. Both are inherently
  live (they hold a connection); the suffix told you the
  runtime, which is the actually-useful information.

### Rename pass

Every `-live` crate is renamed to `-blocking`. All `-live`
crates already have a sans-io codec sibling (verified
2026-05-24), so the work is pure rename -- no codec extraction.

Pool tier:
- `rizer-dist-pool` -> `rizer-dist-pool-blocking`

Node tier:
- `rizer-node` -> `rizer-node-blocking`

Both crates gain the `-blocking` suffix because their tokio
siblings will join the workspace per ADR 0028.

Capability clients (one entry per `-live` crate in the
workspace; verify the list against `ls crates/rizer-*-live`
at sweep time):

```
rizer-app-runtime-live      -> rizer-app-runtime-blocking
rizer-cluster-live          -> rizer-cluster-blocking
rizer-code-live             -> rizer-code-blocking
rizer-cover-live            -> rizer-cover-blocking
rizer-cprof-blocking            -> rizer-cprof-blocking
rizer-eprof-blocking            -> rizer-eprof-blocking
rizer-file-blocking             -> rizer-file-blocking
rizer-fprof-live            -> rizer-fprof-blocking
rizer-global-live           -> rizer-global-blocking
rizer-instrument-live       -> rizer-instrument-blocking
rizer-msacc-live            -> rizer-msacc-blocking
rizer-net-kernel-live       -> rizer-net-kernel-blocking
rizer-persistent-term-live  -> rizer-persistent-term-blocking
rizer-pg-live               -> rizer-pg-blocking
rizer-port-info-live        -> rizer-port-info-blocking
rizer-process-info-live     -> rizer-process-info-blocking
rizer-rpc-live              -> absorbed into rizer-rpc-blocking (see caveat)
rizer-supervisor-live       -> rizer-supervisor-blocking
rizer-sys-live              -> rizer-sys-blocking
rizer-system-info-live      -> rizer-system-info-blocking
rizer-trace-live            -> rizer-trace-blocking
```

(Verify the list against `ls crates/ | grep -- '-live$'` at
sweep time. The list above is the snapshot at the time this
ADR was drafted.)

**Caveat -- `rizer-rpc-live` is an absorption, not a rename.**
A crate named `rizer-rpc-blocking` already exists in the
workspace (the synchronous RPC driver). Wave 1 cannot do a
naive `git mv crates/rizer-rpc-live crates/rizer-rpc-blocking`
without clobbering. The execution sequence is: move
`LiveClient<A, E>` / `LiveError` and the shared lifecycle
plumbing OUT of `rizer-rpc-live` and INTO the existing
`rizer-rpc-blocking`; rename the symbol to `BlockingClient<A,
E>`; update every workspace import; delete `rizer-rpc-live`.
This is one logical commit. Consumers that adopted the shared
base inherit the rename; consumers that roll their
own client struct (e.g. `rizer-cluster-live`'s `ClusterLive`)
are unaffected beyond the crate name change.

### Exceptions

These remain unsuffixed because they don't have a runtime
counterpart and a suffix would be noise:

- `rizer-symbols` -- sans-io types only.
- `rizer-etf` -- sans-io codec.
- `rizer-iff` -- sans-io format.
- `rizer-erldist` -- sans-io codec.
- `rizer-rpc` -- sans-io state machine. Adds `-blocking` and
  `-tokio` siblings under ADR 0028.

The principle: if a crate has no I/O at all and no runtime-
specific behaviour, no suffix.

### `-companion-beams` and other special cases

`rizer-companion-beams` (the peer-side Erlang helper) is named
by what it is, not by a runtime. It produces BEAM bytecode;
naming follows that. No suffix.

`rizer-otp-harness` (test scaffolding) is similarly named by
purpose. The harness gains a `mock-tokio` feature and a
`MockAsyncAdapter` shape; this is internal and does not require
renaming.

### Order of operations

The rename happens alongside the sweep. Each crate's rename is
mechanical:

1. Update `Cargo.toml` package name.
2. Update workspace member entry.
3. Update every `Cargo.toml` that depends on the renamed crate.
4. Update every `use rizer_X_live::...` to `use rizer_X_blocking::...`.
5. Update every `extern crate rizer_X_live` (none should exist
   in 2024-edition code).
6. Update docs / scope doc filenames.
7. Run `cargo xtask preflight` to verify the workspace builds.

A single commit per crate keeps the rename reviewable. Or
parallelise across agents, one crate per agent, with PM
coordinating commits.

## Consequences

- Every `-live` crate is renamed to `-blocking`.
- `rizer-dist-pool` and `rizer-node` gain the `-blocking`
  suffix.
- Documentation links across the workspace update accordingly.
- The pitfall list in `CLAUDE.md` mentioning `-live` crates
  by name gets updated.
- The roadmap (`docs/design/02-roadmap.md`) is rewritten with
  the new names.
- Sister project `diarizer` is not affected; it has its own
  naming.

## Alternatives considered

- **Keep `-live` and add `-live-tokio`**: doubles the suffix
  awkwardly; "live" carries no information once `-blocking`
  and `-tokio` are present.
- **Async-default (sync gets `-blocking`, async unsuffixed)**:
  the Rust ecosystem norm. Rejected because the codec is the
  most-used artifact in the BYO-scheduler case (pattern F)
  and deserves the unsuffixed name. Async is not the default
  in rizer; the runtime-neutral codec is.
- **Different suffix words (`-sync` vs `-async`, or `-rt-blocking`
  vs `-rt-tokio`)**: `-blocking` and `-tokio` are precise
  about what they do; abstract words like `-async` hide the
  runtime choice.
- **`-server` carve-out for OTP-named "_server" capabilities**
  (`rizer-erpc-server`, `rizer-io-server`,
  `rizer-code-server`): matches OTP module-name vocabulary
  for a subset of crates. Rejected because the slight
  vocabulary fidelity is outweighed by the inconsistency: a
  consumer scanning Cargo.toml should see one rule, not two.
  Discoverability of "what crate hosts the X protocol
  locally" wins over OTP-internal-name matching.

## References

- ADR 0006 (naming and prefix) -- `rizer-` prefix is preserved.
  This ADR adds the suffix convention.
- ADR 0017 (phase-9.5 sans-io / -live split) -- `-live` was its
  suffix choice; this ADR supersedes that suffix.
- ADR 0028 (async runtime strategy) -- motivates the paired
  crate structure.
- ADR 0029 (capability triplet) -- codec + sync + async pattern.
- ADR 0031 (host crates) -- uses the `-host` and `-server`
  suffixes.
- `docs/design/06-concurrency-direction.md` -- master strategy.
- `sweep/rename-and-async-buildout.md` -- execution
  plan including the rename pass.
