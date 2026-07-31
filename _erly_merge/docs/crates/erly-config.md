# erly-config

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols`,
`erly-erl-term`, `erly-etf`)

## What this crate is

A typed parser and structural validator for OTP's two config-file
formats: `sys.config` (Erlang term consult-style) and `vm.args`
(line-oriented BEAM startup flags). Input is raw bytes; output is
a typed `SysConfig` or `VmArgs` value that callers (release
managers, deployment tools, validators, hot-config-reload
inspectors) work with directly.

The forcing function is the toolbox-grade test: anyone writing a
release validator, an OTP-release diff tool, or a config-aware
deployment system reaches for a typed, lossless parser as their
first hour of work. The OTP-side path is `application_controller`
calling `erl_prim_loader:read_file/1` followed by an Erlang
parse; programmatic Rust callers want a value, not a subprocess.

References:
`~/github/erlang/otp/lib/kernel/src/application_controller.erl`
(see `check_conf_sys/4` at lines 1979-2005, the canonical sys.config
walker including string-include resolution and last-wins merge);
`~/github/erlang/otp/erts/etc/common/erlexec.c` (canonical
vm.args / -args_file tokenisation for the BEAM launcher);
the `erl(1)` man page for the documented flag surface.

Oracle posture follows ADR 0010 (view-crate inheritance) for
sys.config and ships an OTP-runtime differential oracle for
vm.args:

- **sys.config**: a typed projection over `erly-erl-term`'s
  output, which carries its own oracle. Per ADR 0010 the
  parse-and-validate path inherits that coverage; this crate
  ships real-fixture tests and property tests rather than a
  separate oracle file.
- **vm.args**: structurally novel (line-oriented, not
  Erlang-term-shaped), so it carries its own ADR-0008
  differential oracle. `cargo xtask gen-vm-args-oracle` boots a
  child `erl -args_file <fixture> -boot start_clean -noshell`
  per fixture and captures `init:get_arguments/0`, OTP's
  authoritative parse of the args-file flags. The committed
  `tests/fixtures/vm_args_oracle.toml` pins `parse_vm_args`
  against that capture (see *Test strategy*).

## Scope

A single crate exposing two parser entry points and two typed
value structures. Both parsers are sans-io (`&[u8]` in, typed
value out).

### Public API

```text
// ----- sys.config / app.config (structurally identical) -------------

/// Parse a sys.config / app.config file into a typed [`SysConfig`].
/// Total over the input shape; never panics. Errors are recoverable
/// (typed [`SysConfigError`]).
pub fn parse_sys_config(bytes: &[u8]) -> Result<SysConfig, SysConfigError>;

/// One config file's content. The top-level list has two kinds of
/// entries (per `application_controller:check_conf_sys/4`): app
/// configurations and include directives. Both are surfaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysConfig {
    /// Top-level entries in source order. The order matters: when
    /// the same `AppName` appears twice, last-wins per OTP's
    /// `merge_env/2`; callers that care about the merge result
    /// call [`SysConfig::merged_env`].
    pub entries: Vec<SysConfigEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SysConfigEntry {
    /// `{AppName, [{Key, Value}, ...]}`: one app's config slice.
    App {
        name: erly_symbols::Atom,
        env: Vec<(erly_symbols::Atom, erly_etf::Term)>,
    },
    /// A string literal: an include directive. OTP resolves it
    /// against the sys.config directory and re-parses; this crate
    /// does not perform the I/O (sans-io). Call
    /// [`SysConfig::resolved_with`] with a caller-supplied resolver
    /// to flatten includes before merging.
    Include { path: String },
}

impl SysConfig {
    /// Apply OTP's last-wins merge across all `App` entries. Returns
    /// a `BTreeMap<AppName, BTreeMap<Key, Value>>` with the
    /// post-merge per-app environment. `Include` entries are skipped;
    /// call [`SysConfig::resolved_with`] first to flatten them.
    pub fn merged_env(&self)
        -> BTreeMap<erly_symbols::Atom,
                    BTreeMap<erly_symbols::Atom, erly_etf::Term>>;

    /// Resolve all `Include` entries via a caller-supplied resolver
    /// closure (sans-io), returning a new `SysConfig` with no
    /// `Include` entries remaining. Mirrors OTP's
    /// `check_conf_sys/4`: positional, one-level (non-recursive),
    /// splice App entries at the include's position. Nested includes
    /// (an included file that itself contains an `Include` entry)
    /// surface as `ResolveError::NestedInclude`; OTP's `merge_env/2`
    /// has no clause for string elements and would crash with
    /// `function_clause`. The resolved config composes with
    /// `merged_env` for the full positional last-wins environment.
    ///
    /// Takes `self` by value: every `App` entry survives resolution
    /// unchanged, and an entry carries arbitrary user `Term` values,
    /// so borrowing would deep-copy each one into the result for
    /// nothing. A caller that needs the unresolved config afterwards
    /// clones it explicitly.
    pub fn resolved_with<F, E>(
        self,
        resolver: F,
    ) -> Result<SysConfig, ResolveError<E>>
    where
        F: FnMut(&str) -> Result<Vec<u8>, E>;

    /// Iterator over top-level `Include` entries. Convenience for
    /// callers inspecting include paths without resolving them.
    pub fn includes(&self) -> impl Iterator<Item = &str>;
}

/// Error returned by [`SysConfig::resolved_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError<E> {
    /// The resolver closure failed to produce bytes for the path.
    Resolve { path: String, source: E },
    /// The included file's bytes did not parse as a sys.config.
    Parse { path: String, source: Box<SysConfigError> },
    /// An included file contained a nested include directive.
    /// OTP does not support nested includes; this is a typed error,
    /// not silently dropped and not recursed.
    NestedInclude { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SysConfigError {
    /// The underlying Erlang term parse failed.
    #[error("parse error: {0}")]
    Parse(#[from] erly_erl_term::ParseError),
    /// The file contained zero terms. OTP's `scan_file/1`
    /// (`application_controller.erl:2057-2079`) reads exactly one
    /// term via `erl_scan`/`erl_parse` and then calls `only_ws/1`
    /// (`application_controller.erl:2136-2143`) on the remainder;
    /// non-whitespace trailing content is a hard error (see
    /// `TrailingTerm`). An empty file is a structural error.
    #[error("sys.config file is empty (no terms)")]
    Empty,
    /// The first term was not a list. OTP's
    /// `check_conf_sys/4` walks a list; a non-list top-level is a
    /// structural error.
    #[error("top-level term is not a list (got: {kind})")]
    NotAList { kind: &'static str },
    /// A list element was neither a `{AppName, Env}` 2-tuple nor a
    /// proper string include path. Carries the offending term for
    /// diagnostics.
    #[error("invalid entry: must be a 2-tuple or include string")]
    InvalidEntry { term: erly_etf::Term },
    /// The first element of a top-level 2-tuple was not an atom
    /// (the app name).
    #[error("entry's first element is not an atom (got: {kind})")]
    AppNameNotAtom { kind: &'static str },
    /// The second element was not a proper list of `{Key, Value}`
    /// 2-tuples.
    #[error("entry's second element is not a proper proplist")]
    EnvNotProplist,
    /// A proplist's key was not an atom.
    #[error("proplist key is not an atom (got: {kind})")]
    KeyNotAtom { kind: &'static str },
    /// The sys.config file must contain ONE list ended by `<dot>`;
    /// any trailing non-whitespace, non-comment content is rejected.
    /// `count` is the total number of terms parsed (always >= 2 when
    /// this error fires). Matches OTP's `scan_file/1` -> `only_ws/1`
    /// -> `config_error/0` path
    /// (`application_controller.erl:2057-2079`).
    #[error("sys.config file contains {count} terms; exactly 1 is required")]
    TrailingTerm {
        /// Number of terms parsed (always >= 2 when this error fires).
        count: usize,
    },
    /// A string-style include directive (list of codepoints) contained
    /// a value outside the valid Unicode scalar-value range for a
    /// UTF-8 path (UTF-16 surrogate in 0xD800..=0xDFFF, or > 0x10FFFF).
    #[error("include path contains invalid Unicode codepoint: {value}")]
    InvalidIncludeCodepoint { value: String },
}

/// Render a [`SysConfig`] back to its source text form. Intended
/// primarily for round-trip property tests over canonical,
/// parser-producible values supported by `erly-erl-term`'s printer.
/// Include paths are emitted as decimal Unicode scalar values directly
/// into the output buffer.
/// Whitespace and comments are NOT preserved; no formatting options
/// are exposed. A caller that wants a human-readable,
/// comment-preserving emitter should compose one at the application
/// layer. This function is structural fidelity only.
pub fn render_sys_config(config: &SysConfig) -> String;

// ----- vm.args -------------------------------------------------------

/// Parse a vm.args file into a typed [`VmArgs`] value.
///
/// Tokenisation mirrors OTP's `build_args_from_string` in
/// `erts/etc/common/erlexec.c`, the routine `read_args_file` runs over
/// `-args_file` content (`build_args_from_string(astr, !0)`, comments
/// enabled). Within a line: whitespace (` `, `\t`, `\f`, `\v`) delimits
/// tokens; an unquoted, unescaped `#` starts an end-of-line comment;
/// `"..."` and `'...'` strip their quotes and take the content
/// literally to the closing quote (or end of line); `\X` takes the next
/// char literally.
///
/// Grouping stays line-based, the universal one-flag-per-line vm.args
/// convention: the first token of a line is the flag name (it must
/// start with `-` or `+`), the rest are its arguments.
pub fn parse_vm_args(bytes: &[u8]) -> Result<VmArgs, VmArgsError>;

/// One vm.args file's content.
///
/// OTP's `erlexec.c` tokeniser splits each non-blank,
/// non-comment line on whitespace and treats the result as a
/// flag plus zero or more arguments. Comments start with `#`;
/// quotes and backslash escapes are interpreted by the args-file
/// parser. Environment expansion is not part of the format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmArgs {
    /// Flag entries in source order. Comments and blank lines are
    /// elided.
    pub flags: Vec<VmFlag>,
}

/// One flag entry. Carries the parsed prefix-and-name text
/// (e.g. `"-name"`, `"+P"`, `"-setcookie"`) and zero or more
/// parsed tail arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmFlag {
    /// 1-based source line.
    pub line: u32,
    /// The flag name as it appeared (`-name`, `+P`, etc.).
    pub name: String,
    /// Arguments to the flag. May be empty.
    pub args: Vec<String>,
}

impl VmArgs {
    /// Find a flag by its exact name (`-name`, `+P`, etc.). When
    /// the flag appears multiple times (legitimate for
    /// flag-stacking like `-pa` / `-pz`), all occurrences are
    /// returned in source order.
    pub fn flags_named<'a>(&'a self, name: &str)
        -> impl Iterator<Item = &'a VmFlag>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VmArgsError {
    /// Bytes were not valid UTF-8. vm.args is documented as ASCII
    /// in `erl(1)`; UTF-8 covers ASCII plus tolerates the
    /// occasional non-ASCII path.
    #[error("vm.args bytes are not valid UTF-8 at byte offset {offset}")]
    InvalidUtf8 { offset: usize },
    /// A flag-shaped token did not start with `-` or `+`.
    #[error("malformed flag at line {line}: {token:?}")]
    MalformedFlag { line: u32, token: String },
}
```

### Re-exports

```text
pub use erly_erl_term::ParseError as ErlTermParseError;
pub use erly_etf::Term;
pub use erly_symbols::Atom;
```

`SysConfigError::Parse` carries the term parser's typed `ParseError`
as its payload, `SysConfigError::InvalidEntry` carries the offending
`Term`, and `merged_env` is keyed by `Atom`. `ParseError` is aliased to
the format it belongs to, following `erly-project-lock` and the sibling
release-artifact crates: a bare `ParseError` at this root would read as
"the sys.config failed to parse", when what failed is the Erlang term
syntax underneath it.

### Format details (precise)

**sys.config / app.config.** The two files are structurally
identical; v0.1 ships one parser and applies it to both. Per
OTP's `check_conf_sys/4`:

- The bytes are `file:consult/1`-shaped, but OTP's
  `application_controller:scan_file/1` reads exactly *one* term
  and then calls `only_ws/1` on the remainder. `only_ws/1`
  accepts only ASCII control codes (<= 0x20) and `%` comments;
  any other trailing content makes `config_error/0` return
  `{error, {none, load_file, "configuration file must contain ONE
  list ended by <dot>"}}`. So a second term is a hard error, not
  a silently ignored tail. The crate matches this: it rejects
  trailing non-whitespace, non-comment content via
  `SysConfigError::TrailingTerm`.
- The first term is a list. Each list element is one of:
  - A 2-tuple `{AppName::atom, EnvList::proplist}`.
  - A list-of-integers (Erlang string): an include directive.
    OTP looks the path up via `erl_prim_loader`; we surface it
    as a typed `Include` entry without resolving (sans-io).
- Within an `App` entry's `EnvList`, each element is a 2-tuple
  `{Key::atom, Value::any}`.
- Last-wins merge per OTP's `merge_env/2`: when two `App` entries
  share an `AppName`, the second's keys overwrite the first's;
  unmentioned keys persist. Within a single `App` entry's env,
  duplicate keys retain the *first* per `proplists` semantics.

**vm.args.** OTP's launcher reads `-args_file` content through
`build_args_from_string(astr, !0)` (`erts/etc/common/erlexec.c`,
called from `read_args_file`), the full per-char state machine
with comments enabled. The crate ports that machine, keeping
line-based flag grouping (the universal one-flag-per-line vm.args
convention):

- UTF-8 text.
- `\n`, `\r\n`, and a bare `\r` each end a logical line. OTP
  treats all three as whitespace in its flat token stream;
  recognising bare `\r` keeps classic-Mac line endings from
  polluting the line-level flag-name and comment checks.
- Within a line, whitespace (` `, `\t`, `\f`, `\v`) delimits
  tokens. The first token is the flag name, the remainder are
  its arguments.
- An unquoted, unescaped `#` starts an end-of-line comment; the
  rest of the line is dropped (OTP `Build` -> `Start` ->
  `BuildComment`). A blank or comment-only line is elided.
- `"..."` and `'...'` strip their quotes and take the content
  literally to the closing quote or end of line (`BuildDQuoted`
  / `BuildSQuoted`); `\X` takes the next char literally
  (`AcceptNext`). So `-name "node@host"` yields arg `node@host`,
  and `-name 'a b'` yields arg `a b`. Environment expansion is
  out of domain; the launcher does not perform it on
  `-args_file` content.
- Backslash escaping is line-local in erly's line-grouped model:
  a trailing `\` at the end of a logical line has no following
  character in that line and is dropped. OTP's flat argv stream
  would consume a following newline literally; erly keeps the
  universal one-flag-per-line grouping instead.
- Flag names start with `-` (atom-style) or `+` (numeric-tuning
  family). Anything else at the start of a non-comment,
  non-blank line is `MalformedFlag`.
- A bare `-` or `+` (with no following name) is accepted as a
  flag name. OTP's `erlexec.c` rejects these as malformed at
  launch time; the asymmetry is intentional. erly's role is
  introspection of user-authored config, not validation. A
  caller that wants stricter checking (e.g. as part of a
  pre-flight tool) filters `vm_args.flags()` for length-1 flag
  names themselves.
- A flag may appear multiple times (e.g. multiple `-pa` paths);
  all occurrences are preserved in `VmArgs.flags`.

## Out of scope

### Out of domain

- **Live filesystem I/O for includes.** The crate is sans-io.
  `SysConfig::resolved_with` accepts a caller-supplied resolver
  closure for the bytes-in step, keeping the crate itself free
  of `std::fs`. A thin `std::fs::read` wrapper at the call site
  covers the common case; the closure may also resolve from an
  in-memory map, an archive, or a network store.
- **Schema validation per app.** Whether `kernel` accepts a key
  named `error_logger_format_depth` is an OTP-version-dependent
  schema question. v0.1 validates structure (atom keys, proplist
  shape) only; per-app schema is caller-defined.
- **Flag-semantic validation.** "Is `-P 999999999` over the
  kernel limit?" is a runtime question OTP answers at boot. v0.1
  does not interpret flag values; callers parse the
  `args: Vec<String>` field per-flag.
- **vm.args writing.** No emitter. Callers wanting to
  programmatically build a vm.args render their own bytes; the
  format is trivial enough that an emitter would be one
  caller-side helper, not a crate API.
- **sys.config production-ready emitter.** `render_sys_config`
  is in the Public API but is a structural-fidelity utility only
  (whitespace and comments not preserved; no formatting options).
  A full-featured, human-readable sys.config formatter (comment
  preservation, configurable indentation) is out of domain; the
  right shape is a release-builder concern outside this crate's scope.
- **Environment-variable substitution.** OTP processes
  `$ENV_VAR` references in vm.args via the shell that launches
  `erl`; not a property of the file format itself. v0.1
  preserves the literal `$ENV_VAR` token; callers expanding
  env vars do so post-parse.
- **Salsa, async, logging.** ADRs 0002 / 0003.

### Deferred (with engineering reason)
- **vm.args `-erl_args` boundary.** OTP's `erl` accepts
  `-extra <args>` and `-erl_args` boundary markers that change
  how subsequent tokens are dispatched. v0.1 surfaces these as
  ordinary `VmFlag` entries; callers needing
  pre-/post-boundary partitioning split the `flags` vec at the
  marker themselves. *Engineering reason:* the partitioning
  policy is caller-facing (some tools want the pre-`-extra`
  flags only; some want the post; some want both); v0.1's
  flat vec preserves the information without committing to a
  partitioning shape.
- **`-args_file` recursion.** vm.args may itself reference
  another args file via `-args_file <path>`. OTP's `erlexec.c`
  recurses; v0.1 surfaces it as a `VmFlag` entry without
  recursion. *Engineering reason:* recursion requires I/O
  (sans-io violation); the include-resolver pattern from
  sys.config applies here too and lands in the same follow-on.
- **Borrowed `SysConfig` merged view.** `merged_env` walks
  `entries` once and allocates the owned result its return type
  requires. Per-app merging uses one capacity-sized work vector and
  in-place first-match removal, rotation, and reversal to match OTP's
  list-recursive `merge_app_env` / `get_env_key` shape. The matching
  remains quadratic for duplicate-key-heavy environments. A borrowing
  iterator
  (`merged_env_borrowed(&self) -> impl Iterator<Item = (&Atom, &Atom, &Term)>`)
  could avoid cloning the surviving values, but must retain their
  merge provenance across repeated app entries. It lands when a
  measured consumer justifies that more complex API.
- **Per-app proplist `proplists:get_value/2` semantics.** OTP's
  `proplists` module treats `{Key, Value}` and bare `Key`
  (boolean true) interchangeably. v0.1 only accepts
  `{Key, Value}` 2-tuples per the documented sys.config shape;
  bare-atom keys surface as `EnvNotProplist`. *Engineering
  reason:* sys.config in real-world OTP releases never uses
  bare-atom keys; the `proplists` flexibility is a runtime
  query concern, not a config-file shape concern.

## Definition of done for v0.1

- `parse_sys_config`, `parse_vm_args`, `SysConfig`, `VmArgs`,
  `SysConfigEntry`, `VmFlag`, `SysConfigError`, `VmArgsError`
  implemented as documented.
- `SysConfig::merged_env` implements OTP's last-wins merge.
- `SysConfig::resolved_with` and `ResolveError` implement OTP's
  positional one-level include resolution (sans-io, non-recursive,
  `NestedInclude` typed error).
- `SysConfig::includes` and `VmArgs::flags_named` query helpers.
- Real-fixture corpus: at minimum four committed input files
  under `crates/erly-config/tests/fixtures/`:
  - **sys-empty**: `[].`
  - **sys-typical**: a multi-app config with `kernel`, `sasl`,
    and a synthetic `myapp` section.
  - **sys-with-include**: a config carrying both `App` entries
    and a string-include directive.
  - **vmargs-typical**: a representative vm.args with `-name`,
    `-setcookie`, `+K`, `+P`, `-pa`, comments, and blank lines.
- Oracle posture: per ADR 0010, sys.config is a view crate over
  `erly-erl-term`'s already-oracle-backed output. No
  callgraph-style oracle file is needed for sys.config in v0.1;
  the structural-validation predicate is exercised by per-error
  unit tests and the committed real-fixture corpus.
- vm.args ships an ADR-0008 differential oracle
  (`tests/oracle.rs` + committed `tests/fixtures/vm_args_oracle.toml`,
  regenerated by `cargo xtask gen-vm-args-oracle`) pinning
  `parse_vm_args` against OTP's `init:get_arguments/0`, plus the
  hand-written real fixtures and unit tests that pin behaviour
  against the documented `erlexec.c` tokenisation rules.
- Per-error-variant unit tests exercising each `SysConfigError`
  and `VmArgsError` variant.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied bytes from the user's own toolchain
(release tarballs they built, deployment configs they wrote).
Same-access caveat applies. Parser is total; a malformed input
returns `Err`, never panics. UTF-8 validation on vm.args
guards against non-UTF-8 input; sys.config inherits
`erly-erl-term`'s parse-error handling. No nesting cap is
added at this layer beyond what `erly-erl-term` already
enforces.

## Performance budget

- Workload: a typical sys.config is sub-100KB; a typical
  vm.args is sub-10KB. Parsing is one pass over bytes for
  vm.args, one parse + one structural validation pass for
  sys.config.
- Budget: linear in input size. Cold path: config is parsed
  once at boot or once per release-validation run.
  "Don't be embarrassing" target: a 100KB sys.config parses
  in well under 10ms on a modern host.
- `merged_env` has the OTP-faithful first-match removal cost named
  in the deferred section; this is outside the parse budget and is
  cold-path acceptable until a measured workload earns a borrowed or
  indexed view.
- Benchmarks deferred; the workload is small and bounded.

## Test strategy

- **Unit tests.** Per-error-variant tests for both `SysConfigError`
  (`Parse`, `Empty`, `NotAList`, `InvalidEntry`, `AppNameNotAtom`,
  `EnvNotProplist`, `KeyNotAtom`, `TrailingTerm`,
  `InvalidIncludeCodepoint`) and `VmArgsError`
  (`InvalidUtf8`, `MalformedFlag`).
- **Real fixtures.** Four committed input files (see DoD).
- **Oracle posture.** sys.config inherits the erly-erl-term
  oracle per ADR 0010 (view-crate inheritance): the typed Term
  shape it consumes is already validated against OTP's term
  reader, so a separate sys.config oracle is not warranted
  at v0.1. vm.args carries its own ADR-0008 differential oracle
  (next bullet).
- **vm.args differential oracle** (`tests/oracle.rs`).
  `cargo xtask gen-vm-args-oracle` boots a child
  `erl -args_file <fixture> -boot start_clean -noshell` for each
  curated fixture and captures `init:get_arguments/0`, OTP's
  authoritative parse of the args-file flags, as
  `term_to_binary` hex in `tests/fixtures/vm_args_oracle.toml`.
  The test re-parses each fixture with `parse_vm_args`, projects
  to the init-visible flag set (OTP's `init` reports `-`-prefixed
  flags with the leading `-` stripped and args grouped; it does
  not report `+`-prefixed emulator flags nor erlexec-consumed
  `-env`), and asserts that projection is an in-order
  subsequence of OTP's reported flags with names and argument
  lists matching exactly. A companion test asserts the excluded
  `+`-flags and `-env` are still recovered by the parser, so the
  exclusion is an `init`-boundary property, not a parser gap. The
  committed bytes run by default; no live OTP at test time.
- **Property tests.** Structural round-trip parse-render-parse
  for both vm.args and sys.config over small synthetic
  generators (parsed output equals generator input across the
  round trip; render normalises whitespace, so the property is
  structural, not byte-for-byte). Both are shipped in
  `tests/properties.rs`. For sys.config, the generator produces
  `App` entries (atom app name, including quoted atom forms, up to
  4 atom-keyed env pairs with recursively-generated Term values,
  including map values) and `Include` entries
  (printable ASCII paths); the round-trip calls
  `render_sys_config` then `parse_sys_config`.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. No salsa
(ADR 0003). Std-only plus `erly-symbols`, `erly-erl-term`,
`erly-etf`, `thiserror`. `#![forbid(unsafe_code)]`.

## Open questions

1. **Resolved.** `merged_env` within-entry duplicate keys now use
   first-wins (`entry().or_insert_with()`), matching OTP's
   `application_controller.erl::merge_app_env` chain:
   `get_env_key` removes the first matching override as
   `Tail ++ reverse(Prefix)`, `merge_app_env` reverses the first
   environment into `Res` (lines ~1744-1762),
   `add_env` inserts each pair via `ets:insert` (overwrite-by-key,
   line ~1364), and `get_env` retrieves via `ets:lookup_element` +
   `proplists:get_value` which returns the first match. The prior
   `BTreeMap::insert` loop produced last-wins. Fixed; test renamed
   `within_app_duplicate_keys_are_first_wins`.
2. **Bare-atom keys in sys.config.** OTP's `proplists` module
   also accepts `[some_flag, {key, value}]` (bare atom =
   boolean true); v0.1 rejects bare atoms via
   `EnvNotProplist`. If a real-world fixture surfaces the bare
   form, we loosen to accept and surface as a synthetic
   `Value::Atom('true')`.
3. **App-name atom-quoting.** OTP allows `'Elixir.Foo'` as an
   atom in sys.config. We round-trip via `erly-symbols::Atom`
   which preserves the bytes; the open question is whether the
   `merged_env` BTreeMap key form is the BEAM atom or the
   ModuleRef. v0.1 uses Atom; callers wanting language-aware
   keys reach for `erly_symbols::ModuleRef::elixir`.
4. **vm.args quoting in `-name foo@bar baz`.** Some tools
   write `-name "foo@bar with spaces"`. OTP's `erlexec.c`
   DOES interpret quotes: `build_args_from_string` strips
   surrounding `"`/`'`, processes `\` escapes, and honours `#`
   comments on `-args_file` content (`build_args_from_string(astr,
   !0)`). The crate matches this: the parsed arg is
   `foo@bar with spaces` with quotes stripped, no post-processing
   required. The one deliberate divergence is bare-`\r`
   handling: OTP's flat stream treats `\r` as whitespace and its
   `BuildComment` state ends only on `\n`/`\0`, so a `#` comment
   followed by a bare `\r` and more content would, in OTP, swallow
   the rest as comment. The crate ends a logical line on bare
   `\r` instead, so classic-Mac files parse sensibly rather than
   collapsing into a single comment. Files mixing bare-`\r` line
   endings with mid-line `#` comments are the only case where the
   two differ.

## Notes on design choices

Three load-bearing decisions:

- **Two parsers, two error types.** sys.config and vm.args
  share no syntactic structure; collapsing them under one
  `ConfigError` would push case analysis onto every caller.
- **Includes surfaced, not resolved.** Sans-io. The decision
  to expose `SysConfigEntry::Include` rather than an opaque
  resolver callback at v0.1 keeps the value lossless; the
  resolver pattern is the deferred follow-on.
- **`merged_env` as a method, not a field.** Computing the
  merge eagerly at parse time loses the source-order
  information callers may want (e.g. "where did this key
  first appear"). v0.1 keeps `entries` source-ordered and
  computes the merge on demand.
