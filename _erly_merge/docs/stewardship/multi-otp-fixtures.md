# Multi-OTP fixture infrastructure

The default fixture-regen path runs against the OTP version pinned
in `mise.toml`. Some crates need fixtures captured against
*additional* OTP versions because the format / protocol they read
shipped a meaningful change in a specific OTP minor that the
crate must continue to handle. This doc names the pattern.

## When a crate earns multi-OTP fixtures

A crate carries multi-OTP fixtures when at least one of these is
true:

- The format / protocol shipped a breaking-equivalent change in
  a specific OTP version, and the crate must round-trip both
  the pre- and post-change shapes (e.g. compressed `LitT` in
  `.beam` files dropped between OTP 27 and 28).
- A consumer documented a workload spanning multiple OTP
  versions in production (cross-version diff tooling, forensic
  analysis of older crash dumps).
- An OTP-version-specific defect surfaced that the parser must
  tolerate (no current example; this is the "we'll know it
  when we see it" entry).

A crate that simply parses OTP 28 output and where consumers run
on OTP 28 does not earn multi-OTP fixtures. Single-version is
the default; multi-version is opt-in per the criteria above.

## Layout

Multi-OTP fixtures live under per-version subdirectories of the
crate's existing fixture root:

```
crates/<crate>/tests/fixtures/
├── <existing single-version fixtures, regenerated against the
│   mise-pinned default OTP -- these stay where they are>
└── multi-otp/
    ├── otp-26/
    │   └── <scenario>/...
    ├── otp-27/
    │   └── <scenario>/...
    └── otp-28/
        └── <scenario>/...
```

Single-version fixtures stay at the top level so existing tests
keep working without path changes. Multi-version fixtures live
under `multi-otp/otp-<major>/<scenario>/` so:

- The default fixtures and the multi-version fixtures cannot
  shadow each other.
- A test iterating `multi-otp/` sees only the version-tagged
  fixtures, not the default.
- The version subdirectory name matches the major OTP version
  string `erlang:system_info(otp_release)` returns (`"26"`,
  `"27"`, `"28"`), keeping it simple to map between probe
  output and fixture path.

For crates with multiple "scenarios" (erly-msacc has
`typical-data` and `typical-stats`), the scenario directory
nests inside the version directory, not the other way round.
A consumer interested in "typical-data across all versions"
walks `multi-otp/otp-*/typical-data/`.

## xtask interface

Each crate that opts into multi-OTP fixtures adds support for
an optional `--otp <vsn>` flag on its gen-fixtures command:

```
cargo xtask gen-<crate>-fixtures               # default OTP (mise.toml-pinned)
cargo xtask gen-<crate>-fixtures --otp 26.2.5  # specific OTP version
cargo xtask gen-<crate>-fixtures --otp all
```

Without `--otp`, the command writes to the existing top-level
fixture path (preserving the single-version layout). With
`--otp <vsn>`, the command writes to
`tests/fixtures/multi-otp/otp-<major>/<scenario>/`.

The version number is passed through to `mise exec` so the
subprocess runs under the requested toolchain:
`mise exec erlang@<vsn> -- escript <gen-script>`. The xtask
helper `oracle::shared::mise_exec(version, command)` wraps this
mechanic so individual gen commands do not re-implement the
version-switching logic.

Single-version generators — the ones that only ever run against
the canonical pin — use the sibling
`oracle::shared::mise_exec_for_canonical(command)`, which reads
`otp-matrix.toml`'s `[canonical] erlang` and delegates to
`mise_exec`. Between the two helpers, no oracle generator spawns
`erl`, `erlc`, or `escript` from the ambient `PATH`.

`--otp all` iterates every `[[erlang]]` row in top-level
`otp-matrix.toml` (or a per-crate-declared subset) and writes
fixtures for each. `mise.toml` still names the canonical
single-version toolchain; `otp-matrix.toml` names the exact peer
rows for release coverage and row-specific artifacts.

Run BEAM-dependent regeneration commands through mise even when
the command itself is a Cargo xtask:

```
mise exec -- cargo xtask gen-<crate>-oracle
mise exec -- cargo xtask gen-<crate>-fixtures
```

The OTP binaries (`erl`, `erlc`, `escript`) are pinned inside
xtask by the two helpers above, but the producer toolchains
(`elixir`, `mix`, `rebar3`, `gleam`) are still spawned from the
ambient `PATH` by some generators. `mise current` can report the
intended repo pin while a plain shell still resolves an older
installed executable. The mise-wrapped form makes the canonical
toolchain explicit for those too.

## Oracle generation

Same `--otp` flag applies to `gen-<crate>-oracle`. The probe
script runs under the matching OTP version so its
`binary_to_term` / `xref:m` / equivalent semantics match the
fixture's origin. The oracle TOML schema gains an `otp_version`
column per `[[entry]]` row so test harnesses can route entries
to the right fixture.

A consumer-side test loops over the entries:

```rust
for entry in &oracle.entry {
    let path = match entry.otp_version.as_deref() {
        None => fixtures_dir().join(&entry.fixture).join("payload.bin"),
        Some(vsn) => fixtures_dir()
            .join("multi-otp")
            .join(format!("otp-{vsn}"))
            .join(&entry.fixture)
            .join("payload.bin"),
    };
    let bytes = fs::read(&path).unwrap();
    let parsed = crate::parse(&bytes).unwrap();
    // ... assertions ...
}
```

Tests run on a contributor's machine without all OTP versions
installed: the test reads only the fixtures committed to the
tree. Regenerating multi-OTP fixtures is the work that needs
the alternate toolchains, not running the tests against them.

## CI lane

A separate CI workflow runs `cargo xtask gen-<crate>-fixtures
--otp all` plus `gen-<crate>-oracle --otp all` on a known
reference host (a CI image with every pinned OTP version
installed via mise). The workflow commits the regenerated
fixtures and oracle as a PR for review rather than failing the
build. This is by design: fixtures drift run-to-run on
contributor hardware, and a CI auto-PR is how erly
incorporates the changes deliberately rather than via local
regenerate-and-commit cycles that vary by host.

The CI image is a one-time setup; this stewardship doc does
not specify the workflow YAML. The trigger to build the lane
is the second crate adopting multi-OTP fixtures (the first
crate can run regen locally; the lane earns its place when
multiple crates feed into it).

## Adoption discipline

A crate adopting multi-OTP fixtures:

1. Updates its scope doc with the supported OTP version range
   under the `Trust model` or a new `Supported OTP versions`
   section.
2. Adds an `otp_version` column to its oracle TOML schema if
   the oracle has per-fixture rows.
3. Calls `oracle::shared::mise_exec(version, ...)` from its
   gen command rather than spawning bare `escript`.
4. Adds the alternate OTP versions to `otp-matrix.toml` if not
   already present. This is a deliberate change with implications
   per the no-silent-OTP-drift discipline.

Crates that do not need multi-OTP fixtures continue with the
single-version default. Migration to the layout is opt-in per
crate; there is no flag day.

## Where fixture source files come from

Some `gen-*-fixtures` commands need the OTP source tree to copy
files that are not installed by `mise` (bootstrap `.boot` files,
`.app.src` templates). These commands use a project-local cache
rather than relying on an arbitrary user path.

### OTP source cache

`target/fixture-cache/otp/` holds a full clone of
`https://github.com/erlang/otp.git`. The `target/` directory is
gitignored, so the cache is machine-local and never committed.

`ensure_otp_cache()` in `crates/xtask/src/oracle/cache.rs`
populates the clone on first use. Subsequent calls return the
existing path without a network round-trip. To pull the latest
changes explicitly:

```
cargo xtask sync-fixture-cache
```

`sync-fixture-cache` clones if missing and runs
`git pull --ff-only` if present. The gen commands
(`gen-app-resource-fixtures`, `gen-boot-script-fixtures`) call
`ensure_otp_cache()` automatically, so the cache is transparent
on first use.

The clone is full-depth (not `--depth=1`) so future history
analysis and `git log` queries against the cached repo work
correctly.

### What the cache is not

The cache is for fixture REGENERATION, which is rare. Committed
fixtures already make `cargo test` work without any cache present.
The cache is never populated automatically by `cargo test`.

## What this is not

- This is not the same thing as the live release matrix.
  `just preflight-matrix` runs selected real-OTP tests against
  each peer row. Multi-OTP fixtures are committed artifacts for
  crates whose on-disk or wire corpus needs row-specific bytes.
  A crate can need either, both, or neither.
- This is not adversarial-input or fuzzing infrastructure.
  ADR 0008 / `trust-model.md` apply unchanged.
- This does not change the default ship-time OTP pin. The
  mise.toml `erlang = "X.Y.Z"` line is the canonical
  reference; multi-OTP coverage extends to versions a crate
  declares it supports, not to "every OTP ever."
