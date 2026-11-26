# erly-release test fixtures

## Release archives

The committed tarballs were built with Rust's `tar` and `flate2` crates.
They test the archive layout and the walker's role classification. Their
`.beam` entries are stubs because the walker exposes the module bytes
without decoding them. The `.rel` entries contain period-terminated
Erlang terms, matching the source files `systools:make_tar/2,3` copies.

The tarballs and their structural index are maintained together. The focused
synthetic archive tests in `tests/suite/unit_walk_errors.rs` show how to
construct new cases using the `tar` crate.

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

## The `RELEASES` registry fixtures

Unlike the tarballs, the `RELEASES` registry file does not require a full
release build: the `#release{}` records are hand-authored in
`gen_releases.escript`, and real OTP supplies only the authentic writer
steps: `release_handler`'s exact `io:format` spec, plus a
`file:consult/1` round-trip check before the file is copied in.

- `RELEASES` - a registry file written by OTP 29.0.1 using the
  `do_write_release/3` format
  (`io:format(Fd, "%% ~s~n~tp.~n", [epp:encoding_to_string(utf8), Releases])`,
  `lib/sasl/src/release_handler.erl`). It holds two `#release{}` records
  (`permanent` + `unpacked`) with `kernel` / `stdlib` / `my_app` libs. The
  generator verifies it round-trips through `file:consult/1` (what
  `release_handler` reads back) before writing.

- `RELEASES_empty` -- the literal `"[]. "` that `do_ensure_RELEASES/1` writes
  for a missing registry.

- `gen_releases.escript` -- the generator. Re-run with
  `mise exec -- escript crates/erly-release/tests/fixtures/gen_releases.escript` (writes to
  `/tmp` then copy in) under the pinned OTP to regenerate.

`tests/suite/registry.rs` reads the `RELEASES` fixture, asserts the typed shape,
round-trips it (parse -> write -> parse identical), and confirms the writer's
output re-parses to the same typed value -- the term-equality bar for a
`file:consult` file (byte-for-byte `~tp` formatting is explicitly not the
contract; see `registry.rs`).

## OTP bootstrap scripts

`start.boot` and `no_dot_erlang.boot` are retained OTP 29 bootstrap
fixtures from the earlier standalone fixture corpus. To refresh them,
copy both files from `bootstrap/bin/` in the selected OTP source tree
and review the structural assertions in `tests/suite/boot_script_realfixture.rs`.
