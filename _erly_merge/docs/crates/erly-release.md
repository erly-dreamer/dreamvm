# erly-release

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols`,
`erly-etf`, `erly-beam-format` for module byte exposure,
`erly-appup` for the re-exported `ApplicationStartType`,
`erly-erl-term` for source-text term parsing, and the sibling
parsers `erly-boot-script` / `erly-relup` / `erly-app-resource`
for the typed accessors -- all layer 2-3, same-layer DAGs per
ADR 0009)

## What this crate is

A walker over OTP release artefacts. Input is the raw bytes of a
release tarball (a `.tar.gz` produced by
`systools:make_tar/2,3`, by rebar3's release task, or by Mix
release); output is a typed `Release` value enumerating the
applications it contains, their per-application BEAM modules,
and the parsed release resource (`.rel`) file, plus raw byte
slices into the tarball for the boot-script (`.script` /
`.boot`), upgrade script (`relup`), and runtime config
(`sys.config`, `vm.args`).

The crate also reads and writes the `$ROOT/releases/RELEASES`
registry file that `release_handler` maintains -- the
`file:consult/1`-readable list of `#release{}` records tracking
which releases are `permanent` / `current` / `unpacked` / `old`.
This is the host-side I/O `release_handler.beam` bottoms out in
(named ERLY-OWNED chunk E1 in the caller's
`release-handling-and-dist-applications.md`): the registry
reader/writer plus the master-node atomic backup/rename write.
The sans-io core (parse / encode / pretty-print) is split from a
thin synchronous `std::fs` edge, the same split `erly-cookie`
and `erly-ets-snapshot` use.

This is the sixth and final crate of phase 6 (HCR safety
primitives). `erly-release` answers "what does this release
contain?"; diff crates answer "what changed across two releases?"

The crate decides nothing about whether a release is
*correct* (e.g. all `Application` references in the `.rel`
have matching directory entries; the boot script is
internally consistent). It surfaces the *shape* of the
release, with malformed contents producing typed errors
rather than panics.

Reference: `lib/sasl/doc/references/rel.md` (the `.rel`
syntax), `lib/sasl/doc/references/script.md` (the `.script`
syntax -- not parsed at v0.1, see Out of scope), `lib/sasl/
src/systools_make.erl` (the generator that produces the
tarball layout), `lib/sasl/src/systools_lib.erl` (path
helpers), and `lib/sasl/test/release_handler_SUITE_data/`
(real-tarball test fixtures shipped with OTP).

The OTP release tarball layout is documented at the top of
`systools_make.erl`'s source; the canonical structure is:

```
lib/<App>-<Vsn>/ebin/*.beam
lib/<App>-<Vsn>/ebin/<App>.app
lib/<App>-<Vsn>/ebin/<App>.appup           (optional)
releases/<RelVsn>/<RelName>.rel
releases/<RelVsn>/<RelName>.script         (optional)
releases/<RelVsn>/start.boot               (optional)
releases/<RelVsn>/relup                    (optional)
releases/<RelVsn>/sys.config               (optional)
releases/<RelVsn>/vm.args                  (optional)
erts-<EVsn>/...                            (optional, self-contained tarballs)
```

Tarballs from rebar3 and Mix release follow the same layout,
modulo extra files the OTP spec doesn't require (e.g. Mix's
`releases/COOKIE`, `releases/start_erl.data`). Unknown files
at the tarball root surface as `extras` rather than errors.

Nothing in this crate is wire-format. ADR 0008's differential-
oracle discipline applies via fixture round-trip: real OTP-
shipped tarballs (or systools-generated ones) decoded and
walked, with the structural digest committed.

## Scope

A single crate exposing a typed `Release<'a>` value (borrowed
slices into the tarball bytes), a `from_tarball_bytes`
constructor, a typed `RelSpec` for the parsed `.rel` term, and
an extensive `ReleaseError` enum covering tarball, gzip, and
term-shape failures.

### Input shape

```text
pub fn from_tarball_bytes(bytes: &[u8]) -> Result<Release<'_>, ReleaseError>;
pub fn from_rel_term(term: &erly_etf::Term) -> Result<RelSpec, ReleaseError>;
pub fn from_rel_source_bytes(bytes: &[u8]) -> Result<RelSpec, ReleaseError>;

/// Pre-decompress a gzip-wrapped byte slice without walking the tar
/// archive. Returns a `Cow<[u8]>` -- borrowed for uncompressed input,
/// owned (decompressed) for gzip input. Useful when a caller wants
/// to decompress once and then inspect raw tar bytes or pass them
/// to multiple downstream callers independently.
pub fn decompress_if_gzip(bytes: &[u8]) -> Result<Cow<[u8]>, ReleaseError>;

/// The same, under a caller-supplied output ceiling. Returns
/// `GzipOutputTooLarge` once decompression would exceed
/// `max_output_bytes`. Non-gzip input is returned borrowed and is
/// never measured against the ceiling.
pub fn decompress_if_gzip_limited(
    bytes: &[u8],
    max_output_bytes: usize,
) -> Result<Cow<[u8]>, ReleaseError>;
```

`from_tarball_bytes` is the primary entry. It takes the
**already-decompressed** (or natively uncompressed) tar bytes,
walks the tar archive, and indexes entries by their canonical
role. The returned `Release<'_>` borrows from the **input
slice** passed to the function; callers must keep those bytes
alive for as long as they hold the `Release` or any slice
derived from it.

It does NOT auto-decompress: because the returned `Release`
borrows the input slice, the function has no owned buffer in
which to hold a locally-decompressed copy (and an owned
`OwnedRelease` wrapper is deferred -- see Out of scope). For
gzip-compressed input, call `decompress_if_gzip` first (it
returns a `Cow` the caller keeps alive) and pass the result.
Still-gzipped bytes are detected up front via the gzip magic
header (`\x1f\x8b`) and rejected with
`ReleaseError::GzipNotDecompressed`, whose message points the
caller at `decompress_if_gzip`; this replaces what would
otherwise be a cryptic `ReleaseError::Tar` parse failure.

`from_rel_term` is the term-only entry. It accepts a parsed
`erly_etf::Term` (typically from a downstream `file:consult`
of a `.rel` file the caller extracted on its own) and
produces a typed `RelSpec` independently of any tarball.

`from_rel_source_bytes` accepts raw `.rel` source bytes and
composes `erly_erl_term::parse_term` with `from_rel_term`.
Source-position errors from the term parser surface as
`ReleaseError::SourceParse`.

Typed accessors compose the ready sibling parsers: `Release::boot`
(`.boot` ETF via `erly-boot-script`), `Release::script` (`.script`
source text via `erly-erl-term` + `erly-boot-script::from_term`),
`Release::relup` (`relup` source text via `erly-relup`),
`Release::sys_config` (`sys.config` term via `erly-config`),
`Release::vm_args` (`vm.args` flag file via `erly-config`), and
`ApplicationDir::app` (`<App>.app` source text via
`erly-app-resource`). Each returns `Option<Result<T, ReleaseError>>`
-- `None` when the entry is absent, `Some(Ok(_))` on a successful
parse, `Some(Err(_))` carrying the typed sibling error. The raw
byte slices remain public for callers that want to parse
differently or feed the bytes elsewhere.

`Release::sys_config` composes `erly_config::parse_sys_config` over
`sys_config_bytes` (the single-term `[{App, Env}, ...]` proplist file
read by `application_controller:scan_file/1`); `Release::vm_args`
composes `erly_config::parse_vm_args` over `vm_args_bytes` (the
line-based flag file tokenised the way `erlexec.c` reads an
`-args_file`). Because the walker maps both `sys.config` and
`sys.config.src` to `sys_config_bytes`, a `.src` file with
unexpanded `${VAR}` placeholders is not a valid `file:consult/1`
term and surfaces as `ReleaseError::SysConfig` rather than a
fabricated value.

### The `RELEASES` registry surface

Distinct from the tarball walker, the crate reads and writes the
`$ROOT/releases/RELEASES` registry. The sans-io core operates on
`&[u8]` / `Term` / typed `ReleaseEntry`; the `std::fs` edge
operates on a `&Path`:

```text
// Sans-io core (no I/O).
pub fn parse_releases(bytes: &[u8]) -> Result<Vec<ReleaseEntry>, ReleaseError>;
pub fn from_releases_term(term: &erly_etf::Term)
    -> Result<Vec<ReleaseEntry>, ReleaseError>;
pub fn releases_to_term(entries: &[ReleaseEntry]) -> erly_etf::Term;
pub fn print_releases(entries: &[ReleaseEntry]) -> String;

// Thin std::fs edge.
pub fn read_releases(path: &Path) -> Result<Vec<ReleaseEntry>, ReleaseError>;
pub fn write_releases(path: &Path, entries: &[ReleaseEntry])
    -> Result<(), ReleaseError>;
pub fn write_releases_atomic(dir: &Path, entries: &[ReleaseEntry])
    -> Result<(), ReleaseError>;
pub fn ensure_releases(path: &Path) -> Result<bool, ReleaseError>;
```

The file format is authoritatively OTP's: `release_handler`
writes it with `do_write_release/3` as a leading
`%% coding: utf-8` comment plus one period-terminated list term,
and reads it back with `file:consult/1` (`{ok, [Term]}`). The
term is a list of `{release, Name, Vsn, ErtsVsn, [{Lib, Vsn,
Dir}], Status}` 6-tuples, mirroring `-record(release, {name,
vsn, erts_vsn, libs, status})` (`release_handler.erl:285`).
`Status` is `permanent | current | unpacked | old | tmp_current`.

`write_releases` is the single-node `do_write_release/3` path (a
plain overwrite). `write_releases_atomic` reproduces the local
steps of the master-node `write_releases_m/3`
(`release_handler.erl:2620`): back up the current `RELEASES`,
stage the new content in `RELEASES.change`, `rename` it over
`RELEASES` (the atomic commit on POSIX), then remove the backup;
a failure before the rename leaves the original untouched and a
failed rename restores from the backup. The cross-node fan-out
(running these steps at every master via RPC) is
`release_handler`'s job over the caller's runtime substrate /
`erly-rpc`, not this host-side primitive. `ensure_releases` writes the
literal `"[]. "` for a missing file, matching `do_ensure_RELEASES/1`.

The writer is term-equivalent to OTP's, not byte-identical:
`erly_erl_term::print_term` is not the canonical OTP `~tp`
formatter, but its output round-trips through `file:consult/1`
and through `parse_releases` to the identical typed value, which
is the correctness bar for a `file:consult` term file.

### Output shape

```text
pub struct Release<'a> {
    /// The release name from the .rel file.
    pub name: String,
    /// The release version (also the `releases/<RelVsn>/` directory name).
    pub vsn: String,
    /// The parsed .rel file.
    pub rel: RelSpec,
    /// Per-application directory contents, keyed by application name.
    pub applications: BTreeMap<Atom, ApplicationDir<'a>>,
    /// Raw bytes of the relup file, if present.
    pub relup_bytes: Option<&'a [u8]>,
    /// Raw bytes of the boot script source (.script), if present.
    pub script_bytes: Option<&'a [u8]>,
    /// Raw bytes of the compiled boot file (.boot), if present.
    pub boot_bytes: Option<&'a [u8]>,
    /// Raw bytes of sys.config, if present.
    pub sys_config_bytes: Option<&'a [u8]>,
    /// Raw bytes of vm.args, if present.
    pub vm_args_bytes: Option<&'a [u8]>,
    /// Path -> bytes for tarball entries that did not match any
    /// known role. Includes Mix-specific files like `releases/COOKIE`,
    /// `releases/start_erl.data`, and any `erts-<Vsn>/` contents.
    pub extras: BTreeMap<String, &'a [u8]>,
}

impl Release<'_> {
    /// Parse `relup_bytes` (Erlang source text) via `erly-relup`.
    pub fn relup(&self) -> Option<Result<Relup, ReleaseError>>;
    /// Parse `boot_bytes` (ETF) via `erly-boot-script`.
    pub fn boot(&self) -> Option<Result<BootScript, ReleaseError>>;
    /// Parse `script_bytes` (source text) via `erly-erl-term` +
    /// `erly-boot-script::from_term`.
    pub fn script(&self) -> Option<Result<BootScript, ReleaseError>>;
    /// Parse `sys_config_bytes` (single Erlang term) via `erly-config`.
    pub fn sys_config(&self) -> Option<Result<SysConfig, ReleaseError>>;
    /// Parse `vm_args_bytes` (line-based flag file) via `erly-config`.
    pub fn vm_args(&self) -> Option<Result<VmArgs, ReleaseError>>;
}

pub struct ApplicationDir<'a> {
    pub name: Atom,
    pub vsn: String,
    /// "lib/kernel-10.5", e.g. The directory prefix inside the tarball.
    pub path: String,
    /// Bytes of `<App>.app` if present (typically always present).
    pub app_file_bytes: Option<&'a [u8]>,
    /// Bytes of `<App>.appup` if present.
    pub appup_bytes: Option<&'a [u8]>,
    /// Module name -> compiled .beam bytes.
    pub beams: BTreeMap<Atom, &'a [u8]>,
    /// Path -> bytes for any `lib/<App>-<Vsn>/` entry that did not
    /// match `ebin/*.beam`, `ebin/<App>.app`, or
    /// `ebin/<App>.appup`. Includes `priv/`, `src/` (if shipped),
    /// custom files.
    pub extras: BTreeMap<String, &'a [u8]>,
}

impl ApplicationDir<'_> {
    /// Parse `app_file_bytes` (source text) via `erly-app-resource`.
    pub fn app(&self) -> Option<Result<App, ReleaseError>>;
}

pub struct RelSpec {
    pub name: String,
    pub vsn: String,
    pub erts_vsn: String,
    /// Applications listed in the .rel, in source order. The .rel
    /// must contain `kernel` and `stdlib` per OTP requirements;
    /// we surface that requirement as a parse error (see
    /// `ReleaseError::RelMissingCoreApp`).
    pub applications: Vec<RelApplication>,
    /// Non-fatal structural warnings. Empty when the .rel is fully
    /// valid for both release assembly and relup generation.
    pub warnings: Vec<RelWarning>,
}

pub enum RelWarning {
    /// The application list does not include `sasl`. OTP's
    /// `systools_make:mandatory_applications/4` returns
    /// `{ok, [{warning, missing_sasl}]}` in this case. Hot-code
    /// upgrade generation via `systools:make_relup` treats this as
    /// a hard error; plain release assembly proceeds with the warning.
    MissingSasl,
}

pub struct RelApplication {
    pub name: Atom,
    pub vsn: String,
    /// Defaults to `Permanent` per OTP spec when not specified.
    pub start_type: ApplicationStartType,
    /// Empty when the .rel did not specify; callers wanting the
    /// `.app`-file-derived value resolve via the application's
    /// `app_file_bytes`.
    pub included_apps: Vec<Atom>,
}
```

`ApplicationStartType` is re-exported from `erly-appup`
(identical enum: `Permanent | Transient | Temporary | Load |
None`).

### Re-exports

```text
pub use erly_beam_format::ParsedBeam;
pub use erly_beam_format::BeamError;
pub use erly_boot_script::BootScript;
pub use erly_relup::Relup;
pub use erly_app_resource::App;
pub use erly_config::SysConfig;
pub use erly_config::VmArgs;
pub use erly_erl_term::ParseError as ErlTermParseError;
pub use erly_app_resource::AppResourceError;
pub use erly_boot_script::BootScriptError;
pub use erly_config::{SysConfigError, VmArgsError};
pub use erly_relup::RelupError;
pub use erly_etf::Term;
pub use erly_symbols::Atom;
```

`ParsedBeam` and `BeamError` are re-exported so callers that want
to parse the BEAM bytes in `ApplicationDir::beams` do not need a
direct `erly-beam-format` dependency. `ParsedBeam` is the primary
entry point for BEAM-chunk analysis; `BeamError` is its error type.

`BootScript`, `Relup`, `App`, `SysConfig`, and `VmArgs` are
re-exported so callers pattern-matching the values returned by the
typed accessors (`Release::boot` / `Release::script`,
`Release::relup`, `Release::sys_config`, `Release::vm_args`,
`ApplicationDir::app`) can name the types without adding the sibling
parser crates as direct dependencies.

`ErlTermParseError` is the typed `#[source]` behind
`ReleaseError::{RelSourceDecode, SourceParse, ReleasesSourceDecode}`.
It is aliased rather than re-exported under its own name, following
`erly-project-lock`: a bare `ParseError` at this root would read as
"the release failed to parse", when what failed is the Erlang term
syntax underneath it.

`AppResourceError`, `BootScriptError`, `SysConfigError`, `VmArgsError`
and `RelupError` are the typed `#[source]`s carried by the matching
`ReleaseError` variants; `Term` is what `from_releases_term` /
`from_rel_term` take and `Atom` is the element type of
`Release::applications`. All are surfaces this crate hands a caller, so
all are nameable from its root.

### `ReleaseError`

```text
pub enum ReleaseError {
    /// Gzip header / decode failed. The typed io::Error source is
    /// preserved so callers can inspect the kind (e.g. UnexpectedEof
    /// for a truncated stream vs InvalidData for a malformed header)
    /// without string-matching the message.
    Gzip { source: io::Error },
    /// Input handed to `from_tarball_bytes` starts with the gzip magic
    /// header (\x1f\x8b), but that function needs already-decompressed
    /// tar bytes. It cannot auto-decompress (the returned Release borrows
    /// the input slice). The message points the caller at
    /// `decompress_if_gzip`. Replaces a cryptic Tar parse failure.
    GzipNotDecompressed,
    /// Gzip decompression produced more bytes than the caller's limit.
    /// Only `decompress_if_gzip_limited` returns this.
    GzipOutputTooLarge { limit: usize },
    /// Tar archive walking failed. The typed io::Error source is
    /// preserved (the tar crate wraps its internal TarError into an
    /// io::Error before returning, keeping the kind intact).
    Tar { source: io::Error },
    /// The tarball did not contain `releases/<Vsn>/<Name>.rel`,
    /// or contained more than one such file.
    RelFileMissing,
    RelFileAmbiguous { paths: Vec<String> },
    /// The .rel file in the tarball failed to parse as Erlang source text.
    /// OTP's systools:make_tar copies the .rel verbatim from disk;
    /// .rel files on disk are file:consult/1 format (source text), not ETF.
    RelSourceDecode { source: erly_erl_term::ParseError },
    /// The .rel file's term shape did not match the documented form.
    RelMalformed { detail: String },
    /// The .rel file's mandatory core applications (kernel, stdlib)
    /// were not in the application list.
    RelMissingCoreApp { app: Atom },
    /// A mandatory OTP core application (kernel or stdlib) was present
    /// but with a start type other than `permanent`. OTP's
    /// `systools_make:mandatory_applications/4` rejects non-permanent
    /// start types for kernel and stdlib.
    RelMandatoryAppType { app: Atom, start_type: ApplicationStartType },
    /// A path under `lib/` did not match the `lib/<App>-<Vsn>/`
    /// pattern, or the `<App>` / `<Vsn>` parts could not be parsed.
    BadLibPath { path: String, detail: String },
    /// A `.beam` filename did not parse as `<Module>.beam`.
    BadBeamPath { path: String, detail: String },
    /// Two entries claimed the same role (e.g. two `.rel` files,
    /// two `<App>-<Vsn>/ebin/<App>.app` files for the same app).
    DuplicatePath { role: &'static str, paths: Vec<String> },
    /// The tarball contained `releases/<RelVsn>/...` for two
    /// different `RelVsn` values; this is malformed -- a release
    /// tarball is for one release.
    AmbiguousReleaseVsn { vsns: Vec<String> },
    /// A path inside the tarball was not valid UTF-8.
    NonUtf8Path { detail: String },
    /// A path in the tarball escaped the archive root via `..` or
    /// absolute paths. Always rejected.
    PathTraversal { path: String },
    /// `from_rel_source_bytes` failed at the erly-erl-term layer.
    /// The typed ParseError preserves source position (line, col) and kind.
    SourceParse { source: erly_erl_term::ParseError },
    /// `Release::boot` / `Release::script` failed; the typed
    /// erly-boot-script error is preserved.
    BootScript { source: erly_boot_script::BootScriptError },
    /// `Release::relup` failed; the typed erly-relup error is preserved.
    Relup { source: erly_relup::RelupError },
    /// `ApplicationDir::app` failed; the typed erly-app-resource error
    /// is preserved.
    AppResource { source: erly_app_resource::AppResourceError },
    /// `Release::sys_config` failed; the typed erly-config error is
    /// preserved. A `sys.config.src` with unexpanded `${VAR}`
    /// placeholders is not a valid file:consult/1 term and lands here.
    SysConfig { source: erly_config::SysConfigError },
    /// `Release::vm_args` failed; the typed erly-config error is preserved.
    VmArgs { source: erly_config::VmArgsError },
    /// A filesystem operation in the RELEASES registry reader/writer
    /// failed (read_releases, write_releases, write_releases_atomic,
    /// ensure_releases). The typed io::Error source is preserved so
    /// callers can inspect the kind (NotFound, PermissionDenied, ...)
    /// without string-matching.
    Io { source: io::Error },
    /// The bytes of a RELEASES file could not be parsed as a single
    /// file:consult/1 term. The typed erly-erl-term ParseError preserves
    /// source position and kind.
    ReleasesSourceDecode { source: erly_erl_term::ParseError },
    /// The term in a RELEASES file did not match the registry shape: a
    /// proper list of {release, Name, Vsn, ErtsVsn, [{Lib, Vsn, Dir}],
    /// Status} 6-tuples (release_handler.erl:285).
    ReleasesMalformed { detail: String },
}
```

`Gzip` and `Tar` preserve the typed `io::Error` source rather
than stringifying it.  Callers inspecting the source chain (via
`std::error::Error::source` or `#[source]` from `thiserror`) can
downcast to `io::Error` and read `kind()` to distinguish
truncated streams (`UnexpectedEof`) from malformed headers
(`InvalidData`) without string-matching the formatted message.
This matches the resilience discipline (typed source preserved
across error wrapping; never collapsed to a `String`).

`PathTraversal` is the one security-adjacent check the trust
model justifies: even though we never write to disk, a
malicious tarball might embed `../` paths to confuse a
caller that uses our path strings as filesystem paths.
Rejecting at the parser boundary is cheap insurance.

`RelMissingCoreApp` enforces the OTP-mandated `kernel` and
`stdlib` requirement; its severity matches `erly-spec`'s
duplicate-form errors -- the input was structurally well-formed
but semantically invalid per OTP.

## Out of scope

### Out of domain

- **Validating internal consistency.** Whether every
  application referenced in `.rel` has a matching
  `lib/<App>-<Vsn>/` directory, whether every `.beam` has a
  module-name matching its filename, whether
  `included_apps` references real apps -- consistency
  analysis is policy and lives one level up in a
  higher-tier caller.
- **Boot-script semantics.** Whether the `.script` /
  `.boot` actually starts the system correctly is policy.
  v0.1 does not parse those at all (they are exposed as
  raw bytes); a future typed-script crate could analyse
  them.
- **Code execution.** We do not run the boot script. We do
  not load any BEAMs.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  A salsa adapter would be a focused sibling crate; no
  caller has surfaced the need for incremental
  recomputation over a release tarball.
- **Writing tarballs.** Encoder is out of domain; callers
  generating a release reach for OTP's `systools` or
  `rebar3 release` directly.
- **erts directory introspection.** A self-contained
  tarball ships `erts-<Vsn>/` with the runtime binaries.
  ERTS contents are platform-specific executables and
  shared libraries (different shapes on Linux, macOS,
  Windows). Typed inspection of those binaries is binary
  analysis, not release walking; surfacing them as raw
  `extras` is the faithful shape.

### Implemented typed accessors

The typed `.boot` / `.script`, `relup`, `<App>.app`,
`sys.config`, and `vm.args` accessors are **implemented**, not
deferred: `Release::boot`, `Release::script`, `Release::relup`,
`ApplicationDir::app`, `Release::sys_config`, and
`Release::vm_args` compose the ready sibling parsers
(`erly-boot-script`, `erly-relup`, `erly-app-resource`,
`erly-config`). Each returns `Option<Result<T, ReleaseError>>`.
The earlier "mechanical follow-up wiring" framing was a weak
deferral (no engineering blocker); per the scope-and-completeness
discipline the wiring is done in-release. See the Output shape and
Re-exports sections.

### Deferred (with engineering reason)

- **Streaming / lazy-decompression.** Engineering reason:
  in-memory decompression is the simple and correct shape
  for tarballs of typical size (tens to hundreds of MB). A
  streaming variant would be a fundamentally different I/O
  modality (streaming tar + gzip + term parsing); the cost
  is high enough to defer. No caller with a multi-gigabyte
  release has surfaced the need.
- **Multi-OTP-version real-fixture corpus.** Same constraint
  as `erly-appup`, `erly-relup`, `erly-beam-diff`. v0.1
  ships single-toolchain fixtures.

## Definition of done for v0.1

- `from_tarball_bytes` implemented; total over a well-formed
  tarball with the standard layout. Surfaces every
  `ReleaseError` variant on its corresponding malformed
  input shape.
- `from_rel_term` implemented; total over the documented
  `.rel` term shape (`{release, {Name, Vsn}, {erts, EVsn},
  Applications}`).
- All `ReleaseError` variants reachable; each has a unit
  test triggering it on a constructed input.
- Real-fixture corpus: at minimum two committed release
  tarballs under `crates/erly-release/tests/fixtures/`:
  - one minimal release (kernel + stdlib + sasl + a single
    user application; one `.rel`, no `.relup`, no
    `sys.config`),
  - one comprehensive release (kernel + stdlib + sasl +
    multiple user apps with included_apps and varied
    `start_type`s; with `.rel`, `.script`, `.boot`,
    `relup`, `sys.config`, plus rebar3 / Mix-style
    extras).
  Fixtures regenerate via the crate's `build.rs`, which
  hand-builds tarball bytes via the `tar` crate's writer.
  This is a deliberate v0.1 simplification over the
  systools-make_tar escript path: driving the OTP build
  toolchain reproducibly from an escript probe requires a
  full multi-app release build pipeline that is not
  earned at v0.1. The xtask `gen-release-fixtures`
  subcommand is registered for the future escript-based
  path; v0.1 hand-built tarballs exercise the same
  classification logic (path roles, .rel parsing,
  per-application BEAM indexing) as systools-generated
  ones.
- Unit tests for hand-constructed `RelSpec` term shapes
  (the four `RelApplication` arities: `{App, Vsn}`,
  `{App, Vsn, Type}`, `{App, Vsn, IncApps}`, `{App, Vsn,
  Type, IncApps}`).
- Property test: `from_tarball_bytes(serialise(release))`
  round-trip is **not** in scope for v0.1 (we do not
  serialise tarballs); per-axis property tests cover
  `from_rel_term -> rel_to_term -> from_rel_term`
  equality.
- `RELEASES` registry reader/writer implemented: the sans-io
  core (`parse_releases` / `from_releases_term` /
  `releases_to_term` / `print_releases`) and the `std::fs` edge
  (`read_releases` / `write_releases` / `write_releases_atomic` /
  `ensure_releases`). Verified against a real OTP-29.0.5-produced
  `RELEASES` fixture (parse to expected typed value; read ->
  write -> read fixed point); the atomic write commits and
  cleans up its temp files; `ensure_releases` is byte-identical
  to `do_ensure_RELEASES/1`'s `"[]. "`; the three registry error
  variants (`Io`, `ReleasesSourceDecode`, `ReleasesMalformed`)
  each have a triggering test.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are untrusted tarball bytes. The trust model for
format crates ("user-supplied bytes from the user's own
toolchain; caps fail clean on corrupt input but are not
tuned to defeat attackers") applies, with one extension:
**path traversal** (`../` and absolute paths) is explicitly
rejected at the parser boundary for tarball paths. The tarball
walker never writes to disk, so the canonical Zip-Slip /
Tar-Slip vulnerabilities do not apply directly, but a downstream
caller that takes our exposed paths and uses them on the
filesystem must not be surprised by `..`. Rejecting up-front is
cheap and prevents the foot-gun.

The `RELEASES` registry `std::fs` edge does write, but only to
caller-supplied paths the caller already controls (a node's own
`$ROOT/releases/`); it is single-tenant host I/O, not a sandbox
boundary. Parse failures on registry bytes surface as typed
`Io` / `ReleasesSourceDecode` / `ReleasesMalformed` errors, not
panics.

Gzip and tar parsing trust the underlying crates (`flate2`,
`tar`) for low-level bounds checks; their failure modes
surface as typed `ReleaseError::Gzip` / `Tar` rather than
panics.

**Decompression is bounded by the caller, not by the crate.**
`decompress_if_gzip` inflates without a ceiling, which is the
right default under the same-access caveat below but is a
decompression-bomb shape for a tarball that arrived from
elsewhere. `decompress_if_gzip_limited` takes the ceiling as a
parameter. The bound cannot come from the stream -- gzip's
`ISIZE` trailer is modulo 2^32 and sits after the data, so it
cannot size an allocation made before reading -- and it cannot
be a constant erly picks: real releases decompress to hundreds
of megabytes (see Performance budget), so any constant would
either reject legitimate releases or fail to bound a hostile
one. This is the one place erly-release diverges from
`erly-etf`, which *can* pick a 32 MiB cap because the ETF
compressed wrapper declares its size up front.

Same-access caveat: a user walking their own release.

## Performance budget

- Workload: per-tarball. Real release tarballs reach tens
  to hundreds of MB (a typical release with kernel +
  stdlib + sasl + 5-10 user apps is ~10-50 MB); decompressed
  size is roughly 2-3x that.
- Budget: under 500 ms for a 50 MB compressed tarball on
  cold cache; mostly dominated by gzip + tar walking, both
  of which are O(n) in compressed bytes. The typed-Rel
  parsing and BTreeMap insertion are negligible.
- Benchmarks: not earned at v0.1. The crate is not in any
  hot loop; callers walk a release once per analysis pass.
  If a future incremental analyzer surfaces a perf concern
  (rebuilding the index per recompile) reconsider.

## Test strategy

- **`tests/unit_rel_term.rs`** (19 tests). Hand-constructed
  `Term` values for per-`RelApplication`-arity shapes; asserts
  the produced `RelSpec`. Includes `Term::BigInt` charlist
  codepoint coverage (positive in-range and negative rejection).
- **`tests/accessors.rs`** (11 tests). Round-trips the committed
  fixtures' `.boot` (ETF), `.script` (source text), `relup`, and
  `<App>.app` slices through the typed accessors, plus hand-built
  tarballs for the `sys.config` and `vm.args` accessors; covers the
  `None` (absent-entry) arms and typed-parse-error surfaces.
- **`tests/unit_walk_errors.rs`** (25 tests). Per-`ReleaseError`-
  variant paths from hand-constructed malformed tarballs, plus
  auxiliary `releases/` subdirectory classification and the
  `decompress_if_gzip_limited` output ceiling.
- **`tests/unit_path_traversal.rs`** (7 tests). Path traversal
  rejection tests (`../`, absolute paths).
- **`tests/rel_source_bytes.rs`** (4 tests). `from_rel_source_bytes`
  composed-entry tests.
- **`tests/realfixture.rs`** (4 tests). Decode committed tarballs;
  assert structural digests per the DoD.
- **`tests/proptest_rel_round_trip.rs`** (5 tests). `from_rel_term` /
  `rel_to_term` round-trip property tests plus concrete print
  assertions.
- **`src/walk.rs` inline tests** (6 tests). Path-role classification
  coverage for the canonical tarball walk helper.
- **`tests/registry.rs`** (17 tests). The `RELEASES` registry
  reader/writer. Spine fixture is a real OTP-29.0.5-produced
  `RELEASES` (`tests/fixtures/RELEASES`, generated by
  `tests/fixtures/gen_releases.escript`): parse to the expected
  typed value, writer-output-reparses-to-same-value, and the
  read -> write -> read fixed point against the OTP bytes. Plus
  the empty-registry (`"[]. "`) path, the three error variants,
  and the `std::fs` edge (round-trip write/read, missing-file
  `Io` `NotFound`, idempotent `ensure_releases`, atomic
  write commit + temp-file cleanup over a scratch dir).
- **No fuzz target at v0.1.** Input space is bounded by
  `tar` and `flate2`'s parsers, both of which already have
  fuzz coverage upstream. A targeted fuzz over our `from_
  rel_term` term-walking layer is a follow-on concern if a
  caller surfaces a need; the term parser is small and
  proptest covers it.

## Runtime stance

Sans-io core per ADR 0002 -- the tarball walker depends on
`flate2` (gzip decompression) and `tar` (tar walking), both of
which are pure-data crates with no I/O of their own. They take
`&[u8]` in and yield iterators or buffers; that is consistent
with ADR 0002's "no tokio / async-std at foundation tiers."
ADR 0002 bans *async runtimes* at this tier, not synchronous
`std::fs`; the `RELEASES` registry therefore carries a thin
synchronous `std::fs` edge (`read_releases` / `write_releases` /
`write_releases_atomic` / `ensure_releases`) over its sans-io
core, the same split `erly-cookie` and `erly-ets-snapshot`
already use -- the sans-io functions (`parse_releases` /
`releases_to_term` / `print_releases`) stay I/O-free and are the
ones a non-BYO-substrate caller composing its own byte source reaches
for. `Send + Sync + 'static` at the public surface (where the
`'a` lifetime allows -- `Release<'a>` borrows from the
input slice and is `Send` if `'a: 'static`). No `unsafe`,
no panics on user input.

Std-only plus `erly-symbols`, `erly-etf`, `erly-beam-
format` (re-exported `ParsedBeam` for callers wanting to
parse our `beams.values()` further), `erly-appup`
(re-exported `ApplicationStartType`), `erly-erl-term`
(for the `from_rel_source_bytes` entry composed with
`from_rel_term`), `flate2`, `tar`, `thiserror`.

## Open questions

1. **`Release<'a>` lifetime ergonomics.** The borrowed
   shape requires callers to keep the decompressed bytes
   alive for the lifetime of the `Release`. An owned
   variant (`OwnedRelease`, holding the bytes via `Vec<u8>`
   and using indices instead of slices) lands later if
   callers surface ergonomics complaints. v0.1 ships
   borrowed; the same trade-off `erly-beam-format` made.
2. **Path-canonicalisation policy.** v0.1 stores tarball
   paths as the strings the tar headers carried, with
   `../` and absolute paths rejected. Policy questions
   surfaced by real fixtures: trailing-slash entries,
   case-folding on paths, symlink entries. Document and
   decide as the corpus grows.
3. **Fixture regeneration.** The xtask `gen-release-
   fixtures` runs a multi-step probe escript that compiles
   test apps and invokes `systools:make_tar`. Reasonably
   non-trivial; document the recipe in
   `tests/fixtures/README.md`.
4. **Mix release shape variations.** Mix releases include
   `releases/COOKIE`, `releases/start_erl.data`, and a
   slightly different `.app` file shape. v0.1 surfaces
   Mix-specific files as `extras`; if a Mix-targeting
   caller surfaces, classify them as first-class fields.

## Notes on design choices

Four load-bearing decisions:

- **Borrowed `Release<'a>` over owned.** Tarballs are tens
  to hundreds of MB; cloning every BEAM payload into an
  owned `Vec<u8>` is wasteful when callers typically want
  to slice-and-go. The lifetime cost is moderate (callers
  must keep the input bytes around) but matches the
  `erly-beam-format::ParsedBeam` precedent. An owned
  wrapper lands later if needed.
- **Typed accessors for `sys.config`, `vm.args`.** The typed
  accessors for `.boot`, `.script`, `relup`, and `.app`
  compose ready sibling parsers; `Release::sys_config()` and
  `Release::vm_args()` complete the set by composing
  `erly-config` over `sys_config_bytes` / `vm_args_bytes`. The
  raw byte slices remain public so callers can still parse
  differently or feed the bytes elsewhere. The walker folds
  both `sys.config` and `sys.config.src` into
  `sys_config_bytes`; a `.src` file with unexpanded `${VAR}`
  placeholders is not a valid `file:consult/1` term and
  surfaces as `ReleaseError::SysConfig` rather than a
  fabricated value.
- **Path-traversal rejection at the parser.** Even though
  this crate never writes to disk, downstream callers
  reasonably treat our exposed paths as filesystem-safe.
  Rejecting `..` and absolute paths up-front eliminates a
  category of caller foot-guns at zero meaningful cost.
  This is the one resilience-axis check that lands at v0.1
  per the trust model -- not because we expect malicious
  input, but because the fail-clean contract for downstream
  callers is worth pennies.
- **Typed `SourceParse { source: erly_erl_term::ParseError }`.**
  `from_rel_source_bytes` surfaces the typed `erly_erl_term::ParseError`
  directly, preserving source position (`line`, `col`) and failure kind
  without string-flattening. Consistent with `RelSourceDecode`'s typed
  field. (The original design note suggested a flat `detail: String` to
  keep `ReleaseError` decoupled from `erly-erl-term`'s error type; the
  code was subsequently widened to carry the typed source.)
