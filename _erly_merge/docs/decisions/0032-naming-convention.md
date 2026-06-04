# 0032: Naming convention (adapter-suffix everywhere)

Status: Accepted
Date: 2026-05-24

## Context

The workspace currently uses several naming conventions that
have grown organically:

- Adapter tier: `erly-erldist-blocking` (sync). The tokio
  sibling is planned as `erly-erldist-tokio`.
- Pool tier: `erly-dist-pool` (sync, unsuffixed). The tokio
  sibling is named `erly-dist-pool-tokio` in scope docs.
- Live client tier: `erly-cluster-live`,
  `erly-supervisor-live`, etc. The "live" word distinguished
  from sans-io codec siblings (where they existed).
- Codec tier (post-ADR-0017): `erly-supervisor`, `erly-pg`,
  etc. No suffix.
- Node tier: `erly-node` (sync, unsuffixed). The tokio sibling
  is named `erly-node-tokio` in scope docs.

This mixes three patterns:

1. Sync-is-default, async-is-suffixed (`erly-dist-pool` +
   `erly-dist-pool-tokio`).
2. Both-are-suffixed (`erly-erldist-blocking` +
   `erly-erldist-tokio`).
3. Domain-suffix-meaning-sync (`erly-cluster-live`).

ADR 0028 introduces tokio support across the workspace and
substantially increases the number of paired crates. ADR 0029
makes the triplet (codec + sync client + async client) the
canonical capability shape. A unified naming convention is
needed.

## Decision

### The rule

Every crate uses one of these suffix patterns:

- **No suffix**: sans-io. Foundation crates, protocol crates,
  capability codecs. `erly-erldist`, `erly-supervisor`,
  `erly-pg`. The default is "I have no runtime; I am pure
  state / type machinery."
- **`-blocking`**: blocking runtime. `erly-erldist-blocking`,
  `erly-supervisor-blocking`, `erly-dist-pool-blocking`,
  `erly-node-blocking`.
- **`-tokio`**: tokio runtime. `erly-erldist-tokio`,
  `erly-supervisor-tokio`, `erly-dist-pool-tokio`,
  `erly-node-tokio`.
- **`-host`**: local protocol participation (peers call us).
  Always combined with a runtime suffix:
  `erly-pg-host-blocking`, `erly-pg-host-tokio`. The `-host`
  suffix precedes the runtime suffix.

No `-server` carve-out applies even for capabilities whose
OTP-side name uses "_server" (`erpc_server`, `io_server`,
`code_server`). They are still named `erly-erpc-host`,
`erly-io-host`, `erly-code-host`. OTP's internal module-name
suffix does not leak into our crate naming; the workspace
convention is one rule, one suffix family. See "Alternatives
considered" for the trade-off.

### Rationale

- **Mechanical predictability**: a consumer who sees `erly-X`
  knows it's sans-io. A consumer who sees `erly-X-tokio`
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
  name (`erly-X`) acknowledges that it is the runtime-neutral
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
- `erly-dist-pool` -> `erly-dist-pool-blocking`

Node tier:
- `erly-node` -> `erly-node-blocking`

Both crates gain the `-blocking` suffix because their tokio
siblings will join the workspace per ADR 0028.

Capability clients (one entry per `-live` crate in the
workspace; verify the list against `ls crates/erly-*-live`
at sweep time):

```
erly-app-runtime-live      -> erly-app-runtime-blocking
erly-cluster-live          -> erly-cluster-blocking
erly-code-live             -> erly-code-blocking
erly-cover-live            -> erly-cover-blocking
erly-cprof-blocking            -> erly-cprof-blocking
erly-eprof-blocking            -> erly-eprof-blocking
erly-file-blocking             -> erly-file-blocking
erly-fprof-live            -> erly-fprof-blocking
erly-global-live           -> erly-global-blocking
erly-instrument-live       -> erly-instrument-blocking
erly-msacc-live            -> erly-msacc-blocking
erly-net-kernel-live       -> erly-net-kernel-blocking
erly-persistent-term-live  -> erly-persistent-term-blocking
erly-pg-live               -> erly-pg-blocking
erly-port-info-live        -> erly-port-info-blocking
erly-process-info-live     -> erly-process-info-blocking
erly-rpc-live              -> absorbed into erly-rpc-blocking (see caveat)
erly-supervisor-live       -> erly-supervisor-blocking
erly-sys-live              -> erly-sys-blocking
erly-system-info-live      -> erly-system-info-blocking
erly-trace-live            -> erly-trace-blocking
```

(Verify the list against `ls crates/ | grep -- '-live$'` at
sweep time. The list above is the snapshot at the time this
ADR was drafted.)

**Caveat -- `erly-rpc-live` is an absorption, not a rename.**
A crate named `erly-rpc-blocking` already exists in the
workspace (the synchronous RPC driver). Wave 1 cannot do a
naive `git mv crates/erly-rpc-live crates/erly-rpc-blocking`
without clobbering. The execution sequence is: move
`LiveClient<A, E>` / `LiveError` and the shared lifecycle
plumbing OUT of `erly-rpc-live` and INTO the existing
`erly-rpc-blocking`; rename the symbol to `BlockingClient<A,
E>`; update every workspace import; delete `erly-rpc-live`.
This is one logical commit. Consumers that adopted the shared
base inherit the rename; consumers that roll their
own client struct (e.g. `erly-cluster-live`'s `ClusterLive`)
are unaffected beyond the crate name change.

### Exceptions

These remain unsuffixed because they don't have a runtime
counterpart and a suffix would be noise:

- `erly-symbols` -- sans-io types only.
- `erly-etf` -- sans-io codec.
- `erly-beam-format` -- sans-io format (IFF logic included).
- `erly-erldist` -- sans-io codec.
- `erly-rpc` -- sans-io state machine. Adds `-blocking` and
  `-tokio` siblings under ADR 0028.

The principle: if a crate has no I/O at all and no runtime-
specific behaviour, no suffix.

### `-companion-beams` and other special cases

`erly-companion-beams` (the peer-side Erlang helper) is named
by what it is, not by a runtime. It produces BEAM bytecode;
naming follows that. No suffix.

`erly-otp-harness` (test scaffolding) is similarly named by
purpose. The harness gains a `mock-tokio` feature and a
`MockAsyncAdapter` shape; this is internal and does not require
renaming.

### Order of operations

The rename happens alongside the sweep. Each crate's rename is
mechanical:

1. Update `Cargo.toml` package name.
2. Update workspace member entry.
3. Update every `Cargo.toml` that depends on the renamed crate.
4. Update every `use erly_X_live::...` to `use erly_X_blocking::...`.
5. Update every `extern crate erly_X_live` (none should exist
   in 2024-edition code).
6. Update docs / scope doc filenames.
7. Run `cargo xtask preflight` to verify the workspace builds.

A single commit per crate keeps the rename reviewable. Or
parallelise across agents, one crate per agent, with PM
coordinating commits.

## Consequences

- Every `-live` crate is renamed to `-blocking`.
- `erly-dist-pool` and `erly-node` gain the `-blocking`
  suffix.
- Documentation links across the workspace update accordingly.
- The pitfall list in `CLAUDE.md` mentioning `-live` crates
  by name gets updated.
- The roadmap (`docs/design/02-roadmap.md`) is rewritten with
  the new names.
- Sibling projects are not affected; each maintains its own naming.

## Alternatives considered

- **Keep `-live` and add `-live-tokio`**: doubles the suffix
  awkwardly; "live" carries no information once `-blocking`
  and `-tokio` are present.
- **Async-default (sync gets `-blocking`, async unsuffixed)**:
  the Rust ecosystem norm. Rejected because the codec is the
  most-used artifact in the BYO-scheduler case (pattern F)
  and deserves the unsuffixed name. Async is not the default
  in erly; the runtime-neutral codec is.
- **Different suffix words (`-sync` vs `-async`, or `-rt-blocking`
  vs `-rt-tokio`)**: `-blocking` and `-tokio` are precise
  about what they do; abstract words like `-async` hide the
  runtime choice.
- **`-server` carve-out for OTP-named "_server" capabilities**
  (`erly-erpc-server`, `erly-io-server`,
  `erly-code-server`): matches OTP module-name vocabulary
  for a subset of crates. Rejected because the slight
  vocabulary fidelity is outweighed by the inconsistency: a
  consumer scanning Cargo.toml should see one rule, not two.
  Discoverability of "what crate hosts the X protocol
  locally" wins over OTP-internal-name matching.

## References

- ADR 0006 (naming and prefix) -- `erly-` prefix is preserved.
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
