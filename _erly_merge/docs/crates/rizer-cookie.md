# rizer-cookie

Status: v0.1 ready
Layer: 2 (see xtask layer map; depends on `rizer-symbols`)

## What this crate is

The Erlang authentication-cookie reader. Locates `~/.erlang.cookie`,
validates owner-only permissions, parses the cookie text, and
exposes the result as an [`Atom`]. Two consumers (the EPMD client
and the distribution protocol crate) need the same path-and-
permission rules; centralising them here prevents drift.

Reference: `lib/kernel/src/auth.erl::read_cookie/1` and the
surrounding `check_attributes/4` and `check_cookie/2` clauses in
the OTP source tree.

This crate is small -- a single file's worth -- but its consumers
are load-bearing for cluster connectivity, so v0.1 commits to the
exact OTP rules rather than approximations.

## Scope

A `Cookie` newtype wrapping `Atom`, plus two read entry points:

- `pub fn read_default() -> Result<Cookie, CookieError>` -- reads
  `$HOME/.erlang.cookie`, validates permissions and content,
  returns the cookie. Honest about being I/O at the public
  surface (this crate is the file-reader; sans-io does not apply
  to auth-helper crates per ADR 0002).
- `pub fn read_from_path(path: &Path) -> Result<Cookie, CookieError>`
  -- reads from an arbitrary path. Used by tests and by callers
  that already have the path (release deployments, container
  setups, override flags).
- `Cookie` provides `as_atom() -> &Atom` and `into_atom() -> Atom`
  plus `Display` / `Debug` impls. Construction is private to
  this crate; consumers always go through one of the two read
  entry points.

`CookieError` variants (no `panic!` on user input, no I/O hidden
from the type):

- `NotFound` -- cookie file did not exist (`io::ErrorKind::NotFound`).
- `Io { source: io::Error }` -- any other filesystem error opening
  or reading the file.
- `NotRegularFile { kind: FileKind }` -- file exists but is a
  symlink-to-directory, FIFO, etc. Mirrors OTP's
  `check_attributes` regular-file check.
- `BadPermissions { mode: u32 }` -- on Unix, `mode & 0o077 != 0`.
  Group or other access bits are set, which OTP refuses.
  Windows skips this variant per OTP's `os:type()` branch in
  `check_attributes/4`.
- `EmptyCookie` -- file is empty or contains only trailing
  whitespace; OTP's `check_cookie1([], [])` rule.
- `BadCharacter { byte: u8, position: usize }` -- non-printable
  byte that is not one of OTP's allowed trailing-whitespace
  characters (`\n`, `\r`, space). Matches `check_cookie1`'s
  reject arm.
- `AtomConstruction { source: rizer_symbols::AtomError }` --
  cookie body validates per OTP rules but `Atom::from_utf8`
  rejects (atom-name length cap from `rizer-symbols`).

The `FileKind` type is a small enum with variants `Symlink`,
`Directory`, `Fifo`, `Other(String)` -- enough for the error
message without pulling in a full `std::fs::FileType` re-export.

## Out of scope

- **Cookie auto-creation.** OTP creates a random cookie file
  if `$HOME/.erlang.cookie` does not exist. v0.1 is a reader
  only; `NotFound` is a typed error consumers handle as they
  see fit. Auto-creation is anticipated as a follow-on if a
  consumer demands it (would need a CSPRNG dependency).
- **`-setcookie` flag and environment-variable plumbing.** OTP
  processes `init:get_argument(setcookie)` to override the
  file. The `erl` launcher
  (`erts/etc/common/erlexec.c::build_args_from_env`) honours
  `ERL_FLAGS` / `ERL_AFLAGS` / `ERL_ZFLAGS` env vars by
  appending their contents to the command line, so
  `ERL_FLAGS="-setcookie X"` is the indirect env-var path OTP
  itself supports. Higher-level tooling adds direct env vars:
  Elixir mix releases honour `RELEASE_COOKIE`, generated start
  scripts translate it into `-setcookie`. None of these is a
  library-level concern: rizer-cookie is not the `erl`
  launcher and not a release start script. v0.1 does not
  expose a public string-to-Cookie constructor; callers that
  have a cookie from a flag or env var route it through
  `read_from_path` against a temp file or pass the cookie
  string through whatever wire-protocol path their consumer
  exposes (the dist crate accepts an `Atom` directly when a
  trusted string is the source). Open question 3 records the
  inversion if a use case surfaces.
- **XDG fallback path.** OTP's `read_cookie/0` honours
  `<user_config>/erlang/.erlang.cookie` (per
  `filename:basedir/2`) in two situations: as a secondary
  fallback when `$HOME` is set but `$HOME/.erlang.cookie`
  returns `enoent`, and as the primary path when `$HOME`
  itself is unset. v0.1 covers `$HOME/.erlang.cookie` only --
  the XDG fallback lands when a consumer's deployment surface
  (containers, sandboxed runtimes, environments where the
  user-config dir is the canonical home for app state) needs
  it. Documented as an Open question.
- **Windows permission semantics.** v0.1 skips the
  `BadPermissions` check on Windows, matching OTP's
  `{unix, _}` guard in `check_attributes/4`. Windows ACL
  validation is not in scope.
- **Cookie rotation, expiry, signature.** Erlang's auth model
  is "everyone with the cookie is authenticated"; there is no
  rotation, expiry, or signature concept at this layer. Out
  of scope to introduce one.
- **Salsa, async, logging.** No salsa per ADR 0003; sync I/O
  per ADR 0002 (auth helper, not protocol -- runtime choice
  is not a concern at this layer because the operation is a
  one-shot file read).

## Definition of done for v0.1

- `Cookie` newtype + the two read entry points + `CookieError`
  enum landed per the surface above. No `panic!` on user input;
  no `unwrap` outside tests.
- Permission validation matches OTP's `check_attributes/4`
  exactly: regular-file check on all platforms; `mode & 0o077`
  check on Unix only.
- Cookie content validation matches OTP's `check_cookie/2` +
  `check_cookie1/2` exactly: printable-ASCII body
  (`0x20..=0x7E`), trailing whitespace stripped (`\n`, `\r`,
  space), non-empty body required.
- Tests stage cookie files into temp directories at runtime
  (via `tempfile`) rather than committing them under
  `crates/rizer-cookie/tests/fixtures/`. Git does not preserve
  Unix mode bits portably, and the cookie's mode is part of
  what the validator checks; committing fixtures would force
  every test that exercises permission rules to do its own
  `set_permissions` dance anyway. The runtime-staged approach
  applies uniformly to both the unit tests and the differential
  oracle test.
- Differential test against OTP's `auth:read_cookie/0`-shaped
  semantics: an `escript` probe that exercises a curated set
  of cookie-file-shaped inputs and reports the OTP outcome;
  oracle test asserts our outcome matches. Inputs cover the
  happy path and every reject variant (empty, bad permissions,
  bad characters, trailing whitespace).
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green: `cargo build`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Scope-doc Status bumped to `v0.1 ready` and roadmap updated.

## Performance budget

- Workload: cold path. Called once at consumer startup
  (EPMD probe, distribution-protocol handshake). Not in any
  hot loop.
- Budget: "don't be embarrassing." The whole operation is a
  bounded file read (cookie file is at most a few hundred
  bytes per OTP's 20-character default; atom-name cap is 255
  characters) plus a linear validation pass. Sub-millisecond
  on any platform.
- Benchmarks: not earned. If a workload surfaces where this
  becomes hot, reconsider.

## Test strategy

- **Unit tests.** Synthetic cookie strings exercising every
  `check_cookie` branch: minimal happy path (single ASCII
  character), boundary printable chars (`0x20`, `0x7E`),
  trailing newline, trailing CRLF, trailing space, empty
  string, all-whitespace string, single non-printable byte
  in the middle, length right at the atom cap.
- **Permission tests.** Construct a cookie file in a temp
  directory, set mode to known values (`0o400`, `0o600`,
  `0o644`, `0o400 | 0o010`), verify that only modes
  satisfying `mode & 0o077 == 0` pass on Unix. Skip on
  Windows.
- **Differential oracle (ADR 0008).** `cargo xtask gen-cookie-oracle`
  drives `oracles/cookie/probe.erl` against curated cookie
  contents (passed via stdin or by writing temp files to a
  test directory the probe knows about). The probe runs the
  same logic OTP uses (`check_cookie` + `check_attributes`)
  and emits an outcome verdict per input. Oracle test
  asserts our outcome matches per case.
- **Real fixtures.** Staged at runtime via `tempfile` rather
  than committed: every test that exercises a cookie's
  validation needs both content and a specific Unix mode, and
  git does not preserve mode bits portably. The runtime-
  staged approach applies uniformly to unit tests, permission
  tests, the realistic `read_default` test (HOME pointed at a
  temp dir), and the differential oracle test. The
  `tests/fixtures/cookie_oracle.toml` file IS committed --
  it's the regenerated oracle output, not a fixture file.

## Runtime stance

I/O at the public surface (this crate is the file reader;
ADR 0002's sans-io rule is for protocol crates). `Send + Sync
+ 'static` value types. Std-only at the public surface; no
async, no salsa, no logging dependency. The thin file-read +
permission-check is suitable for any runtime.

## Open questions

1. **Cookie auto-creation.** Out of v0.1 scope. Lands when a
   consumer needs a "first-time setup" path; would pull in a
   CSPRNG dependency.
2. **XDG fallback path.** OTP falls back to
   `<user_config>/erlang/.erlang.cookie` when `$HOME` is
   unset. v0.1 covers `$HOME` only. Lands when a
   consumer's deployment surface (containers, CI, sandboxed
   runtimes) needs it.
3. **Flag and env-var cookie sources.** OTP supports two
   non-file paths to a cookie: the `-setcookie` Erlang flag
   (read by `init:get_argument(setcookie)`), and indirectly
   any flag passed via `ERL_FLAGS` / `ERL_AFLAGS` /
   `ERL_ZFLAGS` env vars that the `erl` launcher appends to
   the command line. Tooling-level env vars (Elixir's
   `RELEASE_COOKIE`, vm.args files, etc.) ultimately
   translate into `-setcookie` via generated start scripts.
   None of these is a standalone-library concern -- rizer
   does not run `erl` and is not a release start script.
   v0.1 deliberately does not expose a `Cookie::from_str`-
   shaped constructor because doing so would let callers
   bypass the file's permission model. Lands as
   `Cookie::trusted_from_str(_)` (or similar safety-named)
   when a consumer surfaces a real use case (likely an
   embedded tool that wants `RELEASE_COOKIE` semantics
   without the file dance).
4. **Cookie length cap.** OTP does not impose a documented
   cap on cookie length beyond the atom-name 255-character
   limit. v0.1 inherits whatever `Atom::from_utf8` enforces.
   Re-evaluate if a consumer wants stricter validation.
5. **~~Oracle input-passing protocol.~~** RESOLVED at item 14.
   Option (b) chosen: inputs.toml declares `content_hex` +
   `mode` per entry, the xtask materialises temp files with
   those properties, and the probe (which is a verbatim copy
   of OTP's `auth.erl` validation functions) reads the paths
   from stdin and emits a verdict line per file. The temp
   directory is created and torn down within a single
   `gen-cookie-oracle` run.
6. **Committed fixture files.** Pre-considered and decided
   against in v0.1: see Test strategy. Re-evaluate if a
   consumer surfaces a workflow where setting modes at
   runtime is awkward (a system test against a real BEAM
   installation, perhaps).

## Notes on design choices

Two load-bearing decisions:

- **Cookie newtype, not bare `Atom`.** Returning an `Atom`
  directly would let cookies be mistakenly compared against
  unrelated atoms in user code. The newtype prevents that
  while allowing the underlying `Atom` to be extracted when
  a consumer genuinely needs it (the dist crate, when
  passing cookie atoms over the wire).
- **No `from_str` public constructor.** A `Cookie::from_str`
  that accepts arbitrary strings would let callers bypass
  the file's permission model and sidestep the validation
  rules OTP enforces. v0.1 routes every cookie through
  `read_default` or `read_from_path`, both of which apply
  the OTP-equivalent checks. If a non-file cookie source
  surfaces (a flag, an environment variable, a service
  override), the constructor that accepts it gets a
  safety-aware name and a documented contract.

## Notes on shape

The public API is designed against
`lib/kernel/src/auth.erl::{read_cookie, check_cookie,
check_attributes}` in the OTP source tree as canonical
references. Validation rules (printable-ASCII body, trailing
whitespace stripping, owner-only Unix permissions, regular-file
requirement) come from those functions verbatim. The `Cookie`
newtype and the typed `CookieError` are this crate's choices.
