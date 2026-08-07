# Version stamp and peer matrix

How erly and dreamvm declare, track, and validate the BEAM toolchain
versions they are built and tested against. This is the design the
per-version bumps (OTP 29.0.1 -> 29.0.5, Elixir 1.20.2 -> 1.20.3,
Gleam 1.16.0 -> 1.18.1) motivated; ADR 0008 (committed differential
oracles) is the foundation it extends.

## Goals

- A single bump of the tracked toolchain is a low-friction, well-checked
  operation: edit one pin, run one regenerator, review one diff.
- The current (single) tracked version is provably correct at every
  commit, with no silent drift between the pin and the dozens of places
  that repeat the version string.
- The design does not preclude later validating against a matrix of peer
  (including older) OTP/Elixir/Gleam versions, but that matrix tier is
  out of scope until there is a concrete need.

## Two-tier validation

The architecture separates *source-of-truth* testing from *breadth*
testing.

### Canonical tier (committed, the gate)

Unchanged from ADR 0008: fixtures and oracle files are generated against
the one canonical pin and committed. They are fast, deterministic,
offline-capable, and -- critically -- make behavioural drift visible as
a reviewable diff. This is what `just gate` / `cargo xtask preflight`
runs. The canonical tier is **not** multiplied across versions; doing so
would lose every property ADR 0008 chose it for (N x storage, N x
regeneration, N x review, and the loss of a single deterministic
oracle).

### Matrix tier (live, additive, deferred)

For each supported peer version, run the differential *live*: erly /
dreamvm output versus the peer toolchain actually installed on disk, on
the same curated inputs. No committed per-version data; the output is a
pass-fail matrix report. This runs in nightly CI or on demand
(`cargo xtask verify-matrix`), not the default gate.

A real matrix needs a *known-differences* mechanism: OTP 28 and 29
genuinely disagree on some inputs, and a live differential must compare
against per-version expectations there rather than against the canonical
oracle. That machinery is part of the matrix tier and is not built yet.

The separation is load-bearing: multi-version coverage without N x the
committed data, and the deterministic canonical gate stays untouched.

## Source of truth: `otp-matrix.toml`

`otp-matrix.toml` is the manifest. It already holds a `[canonical]`
section and peer rows; it becomes the single authority for the tracked
versions, covering OTP, Elixir, and (when a Gleam peer is needed) Gleam:

```toml
[canonical]                # == mise.toml [tools]; the committed-oracle pin
erlang = "29.0.5"
elixir = "1.20.3-otp-29"
gleam  = "1.18.1"

[[erlang]]                 # live-differential peers (latest patch per major)
major = 28
version = "28.5"
# ...
```

`mise.toml` remains the file `mise` reads, but it is a *derived view* of
`[canonical]`. The filename `otp-matrix.toml` is retained (it already
carries Elixir canary rows despite the "otp" prefix); broadening it to
Gleam is consistent with that.

erly is the canonical-pin owner (its `mise.toml` is the one dreamvm
tracks), so `otp-matrix.toml` is authored erly-side. dreamvm carries an
equivalent check against its own `mise.toml`.

## The mechanisms

### `cargo xtask check-otp-matrix` (version-consistency gate)

Extends the existing `otp_matrix::check()`. Beyond the shape / canonical
/ installed-OTP checks it already does, it asserts that every structural
version reference agrees with `[canonical]`:

- `mise.toml` `[tools]` erlang/elixir/gleam == `[canonical]`;
- every committed oracle / provenance TOML's `otp_version` stamp ==
  `[canonical].erlang`;
- (dreamvm) the `PINNED_OTP_VERSION` / `PINNED_ERTS_VERSION` constants
  in `dreamvm-interp`, cross-checked against the discovered OTP
  install's `start_erl.data` / `OTP_VERSION` (the
  `pinned_version_drift` test).

Provenance *comments* (`// verified against OTP ...`) are prose and are
not enforced -- the gate covers structural references only. This is the
DRY mechanism: rather than make every literal a shared const across two
languages and dozens of file types, enforce that every structural
reference agrees. A bump then needs no manual sweep; the gate lists
exactly what is stale.

### `cargo xtask regen-canonical` (one-command bump)

Orchestrates, for the current canonical pin, in dependency order: prime
environment prerequisites (epmd, `mix local.rebar`, the Hex fixture
cache) -> `gen-fixtures` -> every `gen-*-oracle` in write mode -> the
special escripts (r4 RELEASES, messaging transcript) -> report any
trybuild snapshots needing `TRYBUILD=overwrite`. Then `check-otp-matrix`
confirms nothing is stale. A bump is: edit `[canonical]`, `mise
install`, `regen-canonical`, review the diff, commit.

### Lossless oracle capture (`~ts`)

Oracle capture escripts that emit binary text via `io:format` must use
`~ts`, not `~s`. `~s` treats a binary as latin1 chardata, so on the
default unicode device it transcodes high bytes (double-encoding
`<<"cafe"/utf8>>` as `cafÃÂ©`) depending on host locale; `~ts` treats
the binary as UTF-8 and writes its bytes verbatim. For a hypothetical
non-UTF-8 binary capture, a `~w` byte-list is the encoding-agnostic
escape hatch. The discipline keeps committed oracles byte-identical
regardless of which host generated them.

### Gleam mirror parity gate

The erly-gleam-cache hand-mirror of `gleam_core::type_::ModuleInterface`
reshapes per Gleam minor and is the most error-prone surface (the 1.16
-> 1.18 bump missed `Warning`, `Names`, `VariableSyntax` until the
differential corpus caught them). Two guards:

- `cargo xtask check-gleam-schema` walks gleam-core's serialized
  `ModuleInterface` closure (via `metadata.rs`'s `RemapIds`) and
  asserts erly's mirror has field/variant parity, catching a missed
  type at gate time.
- a permanent bincode-equivalence test in erly-gleam-cache asserting
  `BTreeMap` is byte-identical to `im::HashMap` and `bimap::BiMap`
  under `bincode::config::legacy()`, so the "model these with
  `BTreeMap`" reasoning stays verified rather than re-derived each
  bump.

Multi-Gleam-version mirror support is out of scope pre-1.0: erly
validates against the canonical Gleam only, and the mirror targets that
one version.

## Scope

In scope now (canonical tier -- pays off on every bump):

- `check-otp-matrix` oracle-provenance validation (erly; dreamvm mirrors).
- `regen-canonical` orchestrator.
- `~ts` capture standard (landed).
- `pinned_version_drift` test (landed, dreamvm).
- Gleam mirror parity gate + bincode-equivalence test.

Designed-for-but-deferred (matrix tier):

- `cargo xtask verify-matrix` live differential against peers.
- known-differences mechanism for legitimate cross-version behaviour.
- older OTP/Elixir/Gleam peer rows.

When supporting an older version becomes a real requirement, the row
goes in `otp-matrix.toml [[matrix.*]]` and `verify-matrix` exercises it;
no canonical-tier change is needed.
