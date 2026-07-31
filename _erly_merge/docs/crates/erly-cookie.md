# erly-cookie

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols`)

## What this crate is

The Erlang authentication-cookie reader and creator. Locates
the cookie using OTP's two-tier path search (`$HOME/.erlang.cookie`,
falling back to the XDG config path on Linux), validates owner-only
permissions, parses the cookie text, and exposes the result as an
[`Atom`]. Creates a fresh random cookie file when none exists, matching
OTP's `auth:read_cookie` read-or-create semantics. Two callers (the
EPMD client and the distribution protocol crate) need the same
path-and-permission rules; centralising them here prevents drift.

Reference: `lib/kernel/src/auth.erl::{read_cookie/0,
read_cookie/1}`,
`create_cookie/1`, and the surrounding `check_attributes/4` and
`check_cookie/2` clauses in the OTP source tree.

This crate is small -- a single file's worth -- but its callers are
load-bearing for cluster connectivity, so it commits to the exact OTP
rules rather than approximations.

## Scope

A `Cookie` newtype wrapping `Atom`, plus six entry points:

- `pub fn read_default() -> Result<Cookie, CookieError>` -- reads
  the cookie using OTP's two-tier path search (`auth.erl:432-477`,
  Linux only; macOS and Windows are deferred -- see Deferred
  section):
  1. If `$HOME` is set, try `$HOME/.erlang.cookie`. On `enoent`
     only, fall through; on other errors, surface immediately.
  2. Try `$XDG_CONFIG_HOME/erlang/.erlang.cookie`, falling back
     to `$HOME/.config/erlang/.erlang.cookie` when
     `$XDG_CONFIG_HOME` is unset but `$HOME` is set.
  3. If `$HOME` is unset and `$XDG_CONFIG_HOME` is also unset,
     returns `CookieError::NoHomeAndNoXdg`.
  Validates permissions and content at each path tried.
  Honest about being I/O at the public surface (this crate is
  the file-reader; sans-io does not apply to auth-helper crates
  per ADR 0002).
- `pub fn read_from_path(path: &Path) -> Result<Cookie, CookieError>`
  -- reads from an arbitrary path. Used by tests and by callers
  that already have the path (release deployments, container
  setups, override flags).
- `pub fn read_default_ignore_perms() -> Result<Cookie, CookieError>`
  and `pub fn read_from_path_ignore_perms(path: &Path)
  -> Result<Cookie, CookieError>` -- the same two-tier / explicit-path
  readers as `read_default` / `read_from_path` but skipping Unix
  permission enforcement. Use when a bad-permission condition has
  already been detected (e.g. `CookieError::BadPermissions`) and
  the caller wants the value for a warn-and-continue policy. All
  other validations (regular-file, non-empty, printable ASCII body)
  still apply. On Windows both are identical to their non-ignore
  counterparts (no Unix mode bits).
- `pub fn ensure_default() -> Result<Cookie, CookieError>` -- reads
  using the same two-tier search as `read_default`; if no cookie
  is found, creates one at the preferred location: `$HOME/.erlang.cookie`
  when `$HOME` is set, otherwise at the XDG path when
  `$XDG_CONFIG_HOME` is resolvable (OTP `auth.erl:447` and
  `auth.erl:466`). Returns `CookieError::NoHomeAndNoXdg` when
  neither path can be derived. Matches OTP's `auth:read_cookie/0`
  read-or-create semantics. Generated cookies are 20 uppercase
  ASCII letters (`A-Z`), produced by the thread-local CSPRNG
  (`rand::rng()`). Missing parent directories are created before
  the cookie is written. File mode is set to `0o400` (owner
  read-only), matching OTP's `make_info/1`. Parent creation is a
  resilience extension over OTP's direct `file:open/2` call so a
  clean XDG configuration path works without prior setup.
- `pub fn create_at_path(path: &Path) -> Result<Cookie, CookieError>`
  -- generates a fresh cookie and writes it to the given path with
  mode `0o400`, creating missing parent directories first. Used by
  `ensure_default` and directly by callers with a known target path.
  Does not check whether the file already exists; callers wanting
  read-or-create semantics should use `ensure_default`.
- `Cookie` provides `as_atom() -> &Atom` and `into_atom() -> Atom`
  plus `Display` / `Debug` impls. Construction is private to
  this crate; callers always go through one of the entry points
  above.

`CookieError` variants (no `panic!` on user input, no I/O hidden
from the type):

- `NotFound` -- cookie file did not exist (`io::ErrorKind::NotFound`).
- `Io { source: io::Error }` -- any other filesystem error opening,
  reading, writing, or changing permissions on the file.
- `NotRegularFile { kind: FileKind }` -- the resolved target is not
  a regular file (directory, FIFO, etc.). Symlinks are followed
  before this check (OTP uses `file:raw_read_file_info`, which is
  stat, not lstat); a symlink pointing at a valid regular cookie
  file with owner-only permissions is accepted. Mirrors OTP's
  `check_attributes` regular-file guard, which sees the
  stat-resolved type.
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
- `AtomConstruction { source: erly_symbols::AtomError }` --
  cookie body validates per OTP rules but `Atom::from_utf8`
  rejects (atom-name length cap from `erly-symbols`).
- `NoHomeAndNoXdg` -- neither `$HOME` nor `$XDG_CONFIG_HOME` is
  set, so no cookie path can be derived. This is a resilience
  choice, not an OTP mirror: OTP's `auth:read_cookie/0` computes
  the XDG path *first* via `filename:basedir(user_config,
  "erlang")`, and with both env vars unset that call exits in
  `filename:basedir_join_home/1` (a failing
  `{ok,[[Home]]} = init:get_argument(home)` match at
  `filename.erl:1476`) before `auth.erl` reaches its later
  `"No home for cookie file"` branch (`auth.erl:475`). We surface
  a typed error rather than crashing. Distinct from `NotFound`
  (which means the file is absent at a known path).
`Atom` and `AtomError` are re-exported at the crate root
(`pub use erly_symbols::{Atom, AtomError};`): `Cookie::as_atom` hands
back the first, `CookieError::AtomConstruction` sources the second, and
a caller should not need a direct `erly-symbols` dependency for either.

The `FileKind` type is a small enum with variants `Directory`,
`Fifo`, `Other(String)` -- enough for the error message without
pulling in a full `std::fs::FileType` re-export. There is no
`Symlink` variant: symlinks are resolved before the type check.

## Out of scope

### Out of domain

- **`-setcookie` flag and environment-variable plumbing.** OTP
  processes `init:get_argument(setcookie)` to override the file.
  The `erl` launcher
  (`erts/etc/common/erlexec.c::build_args_from_env`) honours
  `ERL_FLAGS` / `ERL_AFLAGS` / `ERL_ZFLAGS` env vars by appending
  their contents to the command line, so `ERL_FLAGS="-setcookie X"`
  is the indirect env-var path OTP itself supports. Higher-level
  tooling adds direct env vars: Elixir mix releases honour
  `RELEASE_COOKIE`, generated start scripts translate it into
  `-setcookie`. None of these is a library-level concern: erly-cookie
  is not the `erl` launcher and not a release start script. The dist
  crate accepts an `Atom` directly when a trusted string is the
  source; callers that have a cookie from a flag or env var pass it
  there or route it through `read_from_path` against a temp file.
  If a `Cookie::trusted_from_str`-shaped constructor is needed,
  it belongs in this crate; the current `Atom`-direct path in
  the dist crate covers callers with a trusted string today.
- **Windows ACL permission validation.** OTP's `check_attributes/4`
  skips the mode check on non-Unix targets; we do the same. Windows
  ACL validation is a distinct system-level concern, not part of
  OTP's cookie semantics.
- **Cookie rotation, expiry, signature.** Erlang's auth model is
  "everyone with the cookie is authenticated"; there is no rotation,
  expiry, or signature concept at this layer. Out of scope to
  introduce one.
- **Salsa, async, logging.** No salsa per ADR 0003; sync I/O per
  ADR 0002 (auth helper, not protocol -- runtime choice is not a
  concern at this layer because all operations are one-shot file
  reads and writes).

### Deferred (with engineering reason)

- **macOS and Windows XDG-equivalent path resolution.** Linux path
  resolution is implemented (`$XDG_CONFIG_HOME` or `~/.config`).
  OTP's `filename:basedir(user_config, "erlang")` resolves to
  `~/Library/Application Support/erlang` on macOS and `%APPDATA%/erlang`
  on Windows. Engineering reason: the cross-platform resolution
  requires per-OS conditional logic or evaluation of the `dirs` /
  `dirs-sys` crate family; the Linux-only implementation uses a
  small inline env-var helper that does not generalise to macOS
  or Windows without new OS-specific branches and a CI test matrix
  that covers those targets. Deferred until a macOS or Windows
  deployment produces a failing test or a filed issue.
  The `NoHomeAndNoXdg` error variant provides a typed signal in the
  meantime; macOS/Windows callers that encounter it can fall back
  to `read_from_path` with a manually computed platform path.

## Definition of done

### v0.1

- `Cookie` newtype + six entry points (`read_default`,
  `read_from_path`, `read_default_ignore_perms`,
  `read_from_path_ignore_perms`, `ensure_default`, `create_at_path`)
  + `CookieError` enum landed per the surface above. No `panic!`
  on user input; no `unwrap` outside tests.
- Permission validation matches OTP's `check_attributes/4`
  exactly: regular-file check on all platforms; `mode & 0o077`
  check on Unix only.
- Cookie content validation matches OTP's `check_cookie/2` +
  `check_cookie1/2` exactly: printable-ASCII body
  (`0x20..=0x7E`), trailing whitespace stripped (`\n`, `\r`,
  space), non-empty body required.
- Cookie generation: 20 uppercase letters (`A-Z`) via
  thread-local CSPRNG, matching OTP's `random_cookie/3` output
  alphabet. File mode `0o400` on Unix, matching OTP's
  `make_info/1`.
- Tests stage cookie files into temp directories at runtime
  (via `tempfile`) rather than committing them under
  `crates/erly-cookie/tests/fixtures/`. Git does not preserve
  Unix mode bits portably, and the cookie's mode is part of
  what the validator checks; committing fixtures would force
  every test that exercises permission rules to do its own
  `set_permissions` dance anyway.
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

## Performance budget

- Workload: cold path. Called once at caller startup
  (EPMD probe, distribution-protocol handshake). Not in any
  hot loop.
- Budget: "don't be embarrassing." The whole operation is a
  bounded file read or write (cookie file is at most a few
  hundred bytes per OTP's 20-character default; atom-name cap
  is 255 characters) plus a linear validation pass. Sub-millisecond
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
  satisfying `mode & 0o077 == 0` pass on Unix. The
  `home_dependent_entry_points` test also exercises the
  `read_default_ignore_perms` routing layer: it reads the HOME
  and XDG paths identically to `read_default`, and (Unix only)
  succeeds on a `0o644` file that `read_default` rejects.
  Skip on Windows.
- **Creation tests.** `create_at_path` produces a 20-char
  uppercase string, file mode `0o400` on Unix, and the created
  file round-trips through `read_from_path`. Missing parent
  directories are created for explicit and XDG paths.
  `ensure_default` creates when absent and returns the existing
  cookie when present.
- **Differential oracle (ADR 0008).** `cargo xtask gen-cookie-oracle`
  drives `oracles/cookie/probe.erl` against curated cookie
  contents (passed via stdin or by writing temp files to a
  test directory the probe knows about). The probe runs the
  same logic OTP uses (`check_cookie` + `check_attributes`)
  and emits an outcome verdict per input. Oracle test asserts
  our outcome matches per case.
- **Real fixtures.** Staged at runtime via `tempfile` rather
  than committed: every test that exercises a cookie's
  validation needs both content and a specific Unix mode, and
  git does not preserve mode bits portably. The runtime-staged
  approach applies uniformly to unit tests, permission tests,
  the realistic `read_default` test (HOME pointed at a temp
  dir), creation tests, and the differential oracle test. The
  `tests/fixtures/cookie_oracle.toml` file IS committed --
  it's the regenerated oracle output, not a fixture file.

## Runtime stance

I/O at the public surface (this crate is the file reader and
creator; ADR 0002's sans-io rule is for protocol crates).
`Send + Sync + 'static` value types. Std-only at the public
surface; no async, no salsa, no logging dependency. The thin
file-read + permission-check + cookie-generation is suitable
for any runtime.

## Open questions

1. **macOS and Windows XDG-equivalent path.** See Deferred section.
   Revisit when a macOS or Windows deployment where `$HOME` is
   unset produces a failing test or a filed issue.
2. **Flag and env-var cookie sources.** A `Cookie::trusted_from_str`
   constructor (likely for an embedded tool wanting
   `RELEASE_COOKIE` semantics without the file dance) would
   belong here with a safety-aware name and a documented
   contract. The current `Atom`-direct path in the dist crate
   covers the need; the constructor is speculative ergonomics
   that waits for a concrete caller profile.
3. **Cookie length cap.** OTP does not impose a documented cap
   on cookie length beyond the atom-name 255-character limit.
   v0.1 inherits whatever `Atom::from_utf8` enforces.
   Re-evaluate if a caller wants stricter validation.
4. **~~Oracle input-passing protocol.~~** RESOLVED at item 14.
   Option (b) chosen: inputs.toml declares `content_hex` +
   `mode` per entry, the xtask materialises temp files with
   those properties, and the probe (which is a verbatim copy
   of OTP's `auth.erl` validation functions) reads the paths
   from stdin and emits a verdict line per file. The temp
   directory is created and torn down within a single
   `gen-cookie-oracle` run.
5. **Committed fixture files.** Pre-considered and decided
   against in v0.1: see Test strategy. Revisit if a concrete
   workflow finds setting modes at runtime awkward (a system
   test against a real BEAM installation, perhaps).
6. **Atomic cookie file creation.** `create_at_path` uses
   `std::fs::write` (open-truncate-write), not an atomic
   `O_EXCL`-then-rename pattern. Two processes racing to create
   the same cookie file can both write partial content; OTP's
   `create_cookie/1` has the same window. For single-process
   tooling this is not a problem. Revisit if a deployment
   spins up multiple processes that each try to
   `ensure_default` concurrently (containers, CI workers).

## Notes on design choices

Three load-bearing decisions:

- **Cookie newtype, not bare `Atom`.** Returning an `Atom`
  directly would let cookies be mistakenly compared against
  unrelated atoms in user code. The newtype prevents that
  while allowing the underlying `Atom` to be extracted when
  a caller genuinely needs it (the dist crate, when
  passing cookie atoms over the wire).
- **No `from_str` public constructor.** A `Cookie::from_str`
  that accepts arbitrary strings would let callers bypass the
  file's permission model and sidestep the validation rules
  OTP enforces. All constructors either read from or write to
  a file that has been through OTP-equivalent checks. If a
  non-file cookie source surfaces (a flag, an environment
  variable, a service override), the constructor that accepts
  it gets a safety-aware name and a documented contract.
- **CSPRNG for generation, not OTP's LCG.** OTP's
  `random_cookie/3` uses a linear-congruential generator seeded
  from `erlang:monotonic_time()`. We use `rand::rng()` (a
  CSPRNG) instead: same output alphabet (20 uppercase letters),
  stronger entropy. A tool builder would not want a weaker RNG
  in a Rust library than OTP uses in Erlang; OTP's LCG is a
  legacy choice.

## Notes on shape

The public API is designed against
`lib/kernel/src/auth.erl::{read_cookie, check_cookie,
check_attributes, create_cookie}` in the OTP source tree as
canonical references. Validation rules (printable-ASCII body,
trailing whitespace stripping, owner-only Unix permissions,
regular-file requirement) and creation rules (20-char uppercase
alphabet, mode `0o400`) come from those functions verbatim.
The `Cookie` newtype and the typed `CookieError` are this
crate's choices.
