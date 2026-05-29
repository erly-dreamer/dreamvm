# erly-release test fixtures

## Approach: hand-built tarballs via the Rust `tar` crate

Running `systools:make_tar` from an escript requires compiled `.beam` files
for every application referenced in the `.rel` (including `kernel`, `stdlib`,
and `sasl` from the OTP installation). The OTP installation path, beam paths,
and code path set-up are all environment-specific and non-trivial to drive
reproducibly from a generic xtask probe without a full OTP release build.

The `cargo xtask gen-release-fixtures` command is wired up and documented for
future use (see `crates/xtask/oracles/release/`), but at v0.1 the fixture
tarballs are **hand-built using the Rust `tar` crate** via a small helper
binary at `crates/xtask/oracles/release/src/build_fixtures.rs`.

This approach is legitimate per the scope doc:

> If `systools:make_tar` proves finicky to drive from an escript, **fall back
> to constructing the tarball bytes directly in Rust using the `tar` crate's
> writer in a build script**. Either approach is fine; document which one was
> taken.

The tarballs exercise the same path classification logic that real OTP-generated
tarballs exercise; the difference is that the `.beam` files inside are
hand-crafted stubs (the first few bytes of a real BEAM header, or just zeroed
bytes for the purpose of testing the tarball walker -- the release walker does
not parse BEAM content).

The `.rel` file bytes are Erlang source text (period-terminated Erlang terms
in `file:consult/1` format). `build.rs` produces them via `format!` in
`build_rel_source` and writes the resulting bytes directly into the tarball.
The crate parses them back via `erly_erl_term::parse_term` (`walk.rs`).
OTP's `systools:make_tar/2,3` copies `.rel` files verbatim from disk into
the tarball as source text; it never ETF-encodes them.

## Fixture files

- `minimal_release.tar` -- Uncompressed tar. Contains `kernel` + `stdlib` +
  `sasl` + `myapp` applications; one `.rel` file; no `relup`, no `sys.config`,
  no `vm.args`. Tests the happy path for the minimal case.

- `comprehensive_release.tar.gz` -- Gzip-compressed tar. Contains the same
  four applications plus a `relup`, `sys.config`, `vm.args`, `.script`, `.boot`,
  and Mix-style extras (`releases/COOKIE`). Tests decompression, all optional
  fields, and extras classification.

- `release_fixtures.toml` -- Structural digest index. Maps each fixture to
  its expected structural summary (app names+versions, BEAM count per app,
  `.rel` shape, presence flags). Used by `realfixture.rs` to assert the walker
  produces the expected structure.

## Regeneration

When the OTP toolchain pin in `mise.toml` is bumped, regenerate with:

```
cargo xtask gen-release-fixtures
```

This runs the probe escript (see `crates/xtask/oracles/release/`) which:
1. Compiles `myapp.erl` and its dependencies.
2. Generates `.app` and `.rel` files.
3. Invokes `systools:make_tar/2` to produce tarballs.
4. Writes them to `tests/fixtures/` and updates `release_fixtures.toml`.

Until the probe is plumbed end-to-end, the hand-built fixtures serve as the
corpus. They are checked in as binary files and should not be hand-edited.
