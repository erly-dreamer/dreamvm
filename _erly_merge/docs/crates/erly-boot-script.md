# erly-boot-script

Status: ready
Release: v0.1
Layer: 2 (depends on `erly-symbols`, `erly-etf`)

## What this crate is

A typed view over `.boot` files: the ETF-encoded
`{script, {Name, Vsn}, Instructions}` triple OTP's `systools`
emits and the BEAM emulator interprets at startup. Input is
either raw `.boot` bytes (`parse_bytes`) or a pre-decoded
`erly_etf::Term` (`from_term`). Output is a typed `BootScript`
value with each load-time instruction modelled as a typed
variant on the `Instruction` enum.

The crate is the load-time program reader. `systools_make`
generates `.boot` files from a release spec; the BEAM
emulator's `init.erl` interprets them step by step
(`init.erl::eval_script/2`, lines 1317-1358); erly-boot-script
sits between the two as the typed-projection layer for tools
that want to inspect, validate, or transform the load-time
program without re-implementing the wire shape.

The crate decides nothing about whether the script is
*executable* (whether the modules in `primLoad` instructions
exist on disk, whether the kernelProcess MFAs are reachable,
whether the start order is correct); it surfaces the *shape*
of the script so callers can layer their own validations.
Stewardship matches the other phase-2 format crates
(`erly-erl-ast`, `erly-beam-format`).

Pairs naturally with the existing release-toolkit cluster
(`erly-release`, `erly-relup`, `erly-appup` *generate* boot
scripts; this *reads* them). Likely callers: release
validators, hot-swap orchestrators, boot-time analysis tools,
custom bootloader builders, embedded-system release auditors.

References:

- `~/github/erlang/otp/erts/preloaded/src/init.erl`:
  - `eval_script/2` lines 1317-1358: the canonical
    instruction interpreter; the closed set of accepted
    instruction tags (anything else fires `'unexpected
    command in bootfile'`)
- `~/github/erlang/otp/lib/sasl/src/systools_make.erl`:
  - `generate_script/4` lines 1209-1249: the canonical
    encoder; reveals the wire-shape order
    (`{script, {Name, Vsn}, Insts}` triple, instructions
    as ETF list)
- Sample bootstrap scripts:
  - `~/github/erlang/otp/bootstrap/bin/start.boot`
  - `~/github/erlang/otp/bootstrap/bin/start_clean.boot`
  - `~/github/erlang/otp/bootstrap/bin/no_dot_erlang.boot`

## Scope

### Crate-wide shape

```text
// Format identification (per ADR 0018).
/// Return true if bytes look like an ETF-encoded .boot file.
/// Checks: 0x83 version byte, SMALL_TUPLE_EXT (104) outer, arity 3,
/// first element is an atom tag (any of the four OTP encodings:
/// ATOM_EXT=100, SMALL_ATOM_EXT=115, ATOM_UTF8_EXT=118,
/// SMALL_ATOM_UTF8_EXT=119), atom content == "script" (6 bytes).
/// Mutual exclusion vs erly-cprof (2-tuple or 3-tuple with integer
/// second element, not a 3-tuple with atom "script") and erly-msacc
/// (LIST_EXT outer). Per ADR 0018. Never panics.
pub fn probe(bytes: &[u8]) -> bool;

// Entry points -- two for input, two for output.
pub fn parse_bytes(bytes: &[u8]) -> Result<BootScript, BootScriptError>;
pub fn encode_bytes(script: &BootScript) -> Vec<u8>;
pub fn from_term(term: Term) -> Result<BootScript, BootScriptError>;
pub fn to_term(script: &BootScript) -> Term;

// `$ROOT` / `$Var` path-placeholder resolution -- sans-io; the caller
// supplies the bindings via a lookup closure. Mirrors
// init.erl::fix_path/2 -> add_var/2.
pub fn resolve_path<'a>(
    path: &str,
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Result<String, ResolveError>;
impl BootScript {
    /// Consumes `self` and rewrites the path strings in place; a
    /// caller that needs the unresolved script keeps a clone. Taking
    /// `&self` meant deep-copying every non-`Path` instruction --
    /// including the arbitrary `Term` trees in `Apply` and
    /// `PrimLoad` -- to change the handful that carry a placeholder.
    pub fn resolve_paths<'a>(
        self,
        lookup: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<BootScript, ResolveError>;
}

pub struct BootScript {
    pub name: String,
    pub vsn: String,
    pub instructions: Vec<Instruction>,
}

pub enum Instruction {
    /// `{preLoaded, [Modules]}` -- modules already loaded into
    /// the runtime by ERTS before any boot-script instruction
    /// runs. Informational at this point in `eval_script`;
    /// reserved so `init` can answer `code:all_loaded/0`-style
    /// queries without re-walking the loader state.
    PreLoaded(Vec<Atom>),

    /// `{progress, Info}` -- a milestone marker. `Info` is an
    /// arbitrary term; in practice OTP only writes atoms
    /// (`preloaded`, `kernel_load_completed`, `modules_loaded`,
    /// `init_kernel_started`, `started`, ...) but the grammar
    /// imposes no restriction -- `init:get_status/0` types
    /// `ProvidedStatus` as `term()`.
    Progress(Term),

    /// `{path, [Paths]}` -- additions to the code-search path.
    /// Each entry is a string (often containing `$ROOT` /
    /// `$<Var>` substitution placeholders). `init` may ignore
    /// the instruction entirely if the runtime was started with
    /// a `-path` command-line flag (see `init.erl::eval_script`
    /// path arm).
    Path(Vec<String>),

    /// `{primLoad, [Modules]}` -- modules to load via the
    /// primitive loader. In embedded mode `init` loads them
    /// eagerly; in interactive mode loading is deferred to the
    /// code server. Order within the list is preserved.
    PrimLoad(Vec<Atom>),

    /// `{kernel_load_completed}` -- 0-element tag tuple marking
    /// the transition from kernel-load to user-load phase.
    /// `init` switches `prim_load` mode based on the embedded
    /// flag at this point.
    KernelLoadCompleted,

    /// `{kernelProcess, Server, {Mod, Fun, Args}}` -- a kernel
    /// process to start in the kernel supervision tree. `init`
    /// monitors and registers it under `Server`.
    /// `mfa` is `ApplyMfa` (carries `Vec<Term>` args), not the
    /// `erly_symbols::Mfa` identity type (which carries an
    /// arity integer).
    KernelProcess { server: Atom, mfa: ApplyMfa },

    /// `{apply, {Mod, Fun, Args}}` -- arbitrary MFA to apply
    /// during boot. Used by `systools` to bootstrap application
    /// startup (`application:start_boot/2` for each application
    /// in the release).
    Apply(ApplyMfa),
}

pub struct ApplyMfa {
    pub module: Atom,
    pub function: Atom,
    /// Arguments as opaque `Term`s. `apply/3` semantics; the
    /// boot-script reader does not interpret them.
    pub args: Vec<Term>,
}
```

### Error type

```text
pub enum BootScriptError {
    /// Top-level term is not the canonical
    /// `{script, {Name, Vsn}, Instructions}` 3-tuple.
    NotScriptTuple { got: TermDescription },

    /// The `{Name, Vsn}` identifier pair is malformed
    /// (not a 2-tuple, or one of the slots is not a
    /// string).
    BadIdentifier { detail: &'static str, got: TermDescription },

    /// The instructions slot is not a proper list.
    InstructionsNotList { got: TermDescription },

    /// An instruction tag tuple's tag is not in the
    /// closed set `init.erl::eval_script` accepts.
    UnknownInstruction { tag: Atom },

    /// An instruction's payload has the wrong shape for
    /// its tag (e.g. `primLoad` payload is not a list of
    /// atoms; `kernelProcess` MFA is not a 3-tuple).
    InstructionShape {
        tag: &'static str,
        got: TermDescription,
    },

    /// ETF decode failed at the byte boundary (only fires
    /// from `parse_bytes`).
    DecodeBytes(erly_etf::DecodeError),
}
```

`TermDescription` is re-exported from `erly-etf`; same idiom
as `erly-supervisor` and the rest of the live-node codecs. So are
`Term` and `DecodeError` (`from_term` takes a `Term`,
`Instruction::Progress` carries one, `DecodeBytes` carries the
`DecodeError`), and `erly_symbols::Atom` for
`UnknownInstruction::tag`. A caller matching those variants needs no
direct dependency on `erly-etf` or `erly-symbols`.

### Behavioural guarantees

1. **Closed instruction set.** `Instruction` enumerates exactly
   the seven tags `init.erl::eval_script/2` accepts. Any other
   tag in the input surfaces as `UnknownInstruction`. If the
   BEAM emulator gains a new instruction in a future OTP, the
   enum gains a variant deliberately.
2. **Order preservation.** `instructions` preserves the source
   order; `primLoad` / `path` / `preLoaded` payload lists also
   preserve their inner order. The boot-time semantics are
   order-sensitive (you cannot `apply` an MFA whose module
   hasn't been `primLoad`ed yet); a reader that re-orders is
   not a reader.
3. **Round-trip.** `parse_bytes(encode_bytes(s)) == Ok(s)` for
   any well-formed `BootScript`; `from_term(to_term(s)) == Ok(s)`
   ditto. Property-tested against constructed
   `BootScript` values.
4. **ApplyMfa args opaque.** `ApplyMfa::args` is `Vec<Term>`. Apply
   semantics make the args arbitrary terms; the reader does
   not project them. Callers that want typed MFA payloads
   layer their own pass.
5. **Strings as String.** `Name`, `Vsn`, and `path` payload
   entries are Erlang strings (lists of codepoints, or
   `STRING_EXT` byte sequences). `erly-etf`'s decoder
   normalises both wire shapes to the same logical
   string-of-codepoints; we surface them as Rust `String`. Any
   non-string-shaped slot surfaces as the relevant
   `BadIdentifier` or `InstructionShape` variant.

## Out of scope

### Out of domain

- **Executing the script.** The reader produces a typed value;
  it does not call `apply`, load modules, or start kernel
  processes. Execution is the BEAM emulator's job.
- **Validating that referenced modules / MFAs exist.** A
  `primLoad` entry naming a module without a corresponding
  `.beam` file is malformed-at-execution-time but not
  malformed-at-parse-time. Callers cross-reference against
  actual artefacts.
- **`preLoaded` cross-check against the ERTS build-time preload
  list.** The set of preloaded modules is fixed by ERTS at build
  time; comparing the `preLoaded` instruction's payload against
  that list catches release/runtime drift. This is the same
  class of cross-reference-against-external-data as module/MFA
  validation above: a reader surfaces the script's content;
  cross-referencing against runtime or build-time facts is the
  caller's job.
- **Generating boot scripts from release specs.** That is
  `erly-release`'s domain (it analyses the release graph and
  emits the script; this crate would be the verifier of the
  output).
- **Comparing two boot scripts.** A `diff_scripts(left, right)
  -> ScriptDiff` analogue to `erly-beam-diff` is a separate
  crate's responsibility: `erly-beam-diff` reads one `.beam`
  file and diffs pairs; a boot-script diff crate would do the
  same. Reading a single script and diffing two are different
  responsibilities.
- **Salsa, async, logging.** Sans-io per ADR 0002. No
  incremental adapter at v0.1.

### Speculative ergonomics

Sugar layered on an already-complete functional surface. Not
completeness gaps per `scope-and-completeness.md`; each waits
for a caller to justify its shape.

- **Typed MFA arg projection for known `kernelProcess` /
  `application:start_boot` calls.** `application:start_boot/2`
  always carries `[AppName, AppType]`; the `kernelProcess` for
  `application_controller` always carries the unwrapped
  application data. A typed projection per known call would
  give callers structured access without reaching into
  `Vec<Term>`. The syntactic surface (`Instruction::Apply` with
  `ApplyMfa::args: Vec<Term>`) is complete; deciding which
  `apply` calls are application starts is semantic analysis
  layered on top. A typed projection is derivable from the
  shipped data, and the shape would follow whatever a caller's
  analysis needs.
- **Typed `Path` enum for unresolved placeholders.** Instead of
  resolving placeholders to owned strings (see `resolve_path` /
  `resolve_paths`), a typed `Path` enum (`Literal(String)`,
  `VarSubst { var: String, suffix: String }`) would let callers
  pattern-match on the unresolved structure without string
  parsing. The shipped `resolve_*` API covers the functional
  need (a boot driver wants resolved strings to hand to the code
  path). A typed unresolved view is sugar on that complete
  surface, and the shape would follow whatever a rewriting or
  analysis caller needs.

## Definition of done for v0.1

- `BootScript`, `Instruction`, `ApplyMfa` types with the documented
  fields.
- Four entry points (`parse_bytes`, `encode_bytes`, `from_term`,
  `to_term`) implemented; `parse_bytes` and `from_term` total
  over their input shapes; `encode_bytes` and `to_term` total
  over a valid `BootScript`.
- `BootScriptError` with all six variants reachable via unit
  tests.
- Unit tests cover: each `Instruction` variant decode + encode
  + round-trip; each error variant; the empty-instructions case;
  multi-arg MFAs; multi-codepoint strings (UTF-8); short-form
  `STRING_EXT` decode (ASCII path entries) maps to the same
  `Path` value as long-form list-of-codepoints decode.
- Real-fixture corpus: committed `.boot` files under
  `crates/erly-boot-script/tests/fixtures/`, each exercising
  a distinct shape:
  - `start.boot` (the canonical bootstrap; exercises all seven
    instruction tags; ~22 instructions).
  - `no_dot_erlang.boot` (variant disabling the user's
    `.erlang` script; 21 instructions; differs in `apply`
    instructions).

  Two fixtures, not three: at OTP 29 the bootstrap `start.boot`
  and `start_clean.boot` are byte-identical (Makefile-installed
  copies of the same `start_clean.rel.src` source per
  `erts/start_scripts/Makefile`), so the apparent third fixture
  would be redundant. A third fixture can be added if a
  structurally different shape surfaces; the existing two cover
  all seven instruction tags between them.

  Fixtures regenerate via `cargo xtask gen-boot-script-fixtures`
  copying from `~/github/erlang/otp/bootstrap/bin/*.boot`
  against the `mise.toml`-pinned OTP toolchain.
- Round-trip test against each real fixture:
  `parse_bytes(bytes) -> script; encode_bytes(&script) ->
  bytes2; parse_bytes(bytes2) == Ok(script)`. Byte-level
  identity is *not* required (ETF has multiple legal encodings
  for the same logical term, e.g. `STRING_EXT` vs list-of-
  small-integers); structural round-trip through the parsed
  value is the invariant.
- Round-trip property test: proptest generators for each
  `Instruction` variant compose into a `BootScript` generator;
  `parse_bytes(encode_bytes(arbitrary)) == Ok(arbitrary)`.
- ADR 0018 probe function tested via `tests/probe.rs` with
  positive and mutual-exclusion negative cases.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five workspace gates green.
- Scope-doc Status set to `ready`; per-crate at-a-glance row
  in `02-roadmap.md` updated.

## Trust model

Per format-crate tier. Inputs are user-supplied `.boot` bytes
from the user's own toolchain (typically `systools:make_script`
output). Same-access caveat applies. The parser fails clean on
malformed input (returns `Err`, never panics) but does not
defend against adversarial input designed to exhaust resources;
hard caps as correctness bounds, not security limits. ADR's
trust-model defaults apply.

## Performance budget

- **Workload.** Per-`.boot`-file. A typical release ships a
  handful of boot scripts (one per release variant); reading
  them at release-load time is the realistic upper bound.
  `start.boot` is ~6 KB on disk and decodes to ~22
  instructions.
- **Budget.** Under 100 microseconds per `parse_bytes` call on
  a typical release boot script. Bounded by `erly-etf` decode
  cost (which dominates) plus per-instruction projection.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger
  is a workload that parses hundreds of boot scripts per second
  (e.g. a CI-tier release-validator across a fleet of release
  variants).

## Test strategy

- **Unit tests** (`tests/decoding.rs`, `tests/encoding.rs`,
  `tests/round_trip.rs`): per-instruction decode + encode +
  round-trip; per-error-variant; edge cases (empty
  instructions, multi-arg MFA, UTF-8 strings, STRING_EXT
  vs LIST decoding).
- **Real fixtures** (`tests/realfixture.rs`): two committed
  `.boot` files from the OTP bootstrap. Test asserts the
  parsed `BootScript` for each has the expected `name`, `vsn`,
  instruction count, and at least one of each instruction-tag
  the script is known to contain. Round-trip through
  `encode_bytes` and re-parse asserts structural identity.
- **Round-trip property tests** (`tests/proptest_round_trip.rs`):
  proptest generators for each `Instruction` variant; depth-
  bounded MFA arg generation (depth <= 3 to keep the search
  space tractable); top-level invariant
  `parse_bytes(encode_bytes(arbitrary)) == Ok(arbitrary)`.
- **ADR 0018 probe tests** (`tests/probe.rs`, 22 tests):
  positive case for real `.boot` bytes; negative cases for 20
  format families (plain ETF term, BEAM file, ETF nil, short
  truncations, etc.); empty-input edge case. Covers the `pub fn
  probe(bytes: &[u8]) -> bool` function declared in the public
  API surface.
- **No separate oracle.** Per ADR 0010 (view-crate inheritance
  criterion), this crate is a typed projection over
  `erly-etf` `Term`s; the ETF-decoding oracle in `erly-etf`
  carries the byte-level wire-shape coverage. The
  `BootScript`-level projection is exercised by real-fixture
  round-trip plus property tests; an instruction tag this
  crate does not understand surfaces as `UnknownInstruction`
  with the offending tag, which is testable without a
  separate oracle.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002. Pure data + pure
parsers. Std-only at the public surface plus `erly-symbols` and
`erly-etf`. No async, no salsa, no logging.

## Open questions

1. **Forward-compat strategy when ERTS adds a new instruction.**
   v0.1 surfaces unknown tags as `UnknownInstruction { tag }`,
   forcing the enum to gain a variant deliberately when ERTS
   evolves. An alternative is an `Other(Term)` catch-all that
   preserves the unknown shape so existing callers continue
   working. The catch-all is tempting because boot scripts are
   rare-write / many-read; the closed enum is honest because
   "unknown" is genuinely a "stop and think" event for any
   caller doing semantic analysis. v0.1 ships the closed
   enum; revisit if forward-compat pressure materializes in
   practice.
2. **Source-text rendering (speculative ergonomics).** The
   `start.boot` ETF output has a sibling `start.script` text
   file (the rendered tuple form; `systools_make.erl` lines
   1230-1234 write both). A `render(script: &BootScript) ->
   String` would let callers produce the `.script` form from a
   parsed `BootScript`. The typed `BootScript` plus `to_term`
   is the complete functional surface; a text renderer is sugar
   on top. Not a completeness gap per
   `scope-and-completeness.md`.
3. **Cross-version differential testing.** Boot-script wire
   shape has been stable for decades but instruction-payload
   sub-shapes (`apply` MFA conventions, `progress` atom
   vocabulary) drift slowly. A cross-OTP-version test
   parsing the same release source's boot scripts through
   this crate against a matrix of OTP versions would catch
   payload drift. *Trigger:* the multi-OTP fixture CI lane
   graduates to mandatory.

## Notes on design choices

- **Two entry-point pairs.** `parse_bytes` / `encode_bytes`
  cover the typical case (`.boot` files are bytes); `from_term`
  / `to_term` cover callers who already have the term value
  (e.g. extracted from a release tarball by `erly-release`).
  Sharing the typed-projection logic keeps the two paths
  consistent. `from_term` takes the term by value so the
  subterms it keeps -- `{progress, Info}` payloads and the
  arbitrary `Args` list of every `apply` / `kernelProcess` MFA
  -- are moved out rather than deep-copied; callers who need
  the input term afterwards clone before calling. Same contract
  as `erly_erl_ast::parse_forms`, and as the sibling `.app` /
  `.appup` / `.relup` readers.
- **Closed `Instruction` enum.** OTP's set is closed by
  `init.erl::eval_script`'s pattern match (anything else fires
  `'unexpected command in bootfile'`). We mirror that. The
  honest signal to a caller doing semantic analysis is
  "unknown tag", not "carry it through opaquely."
- **`ApplyMfa::args` opaque.** Apply semantics make these arbitrary
  terms; projecting them eagerly is wrong-shape work. Callers
  that want typed walks for known calls layer them on top.
- **No `Display`-based source rendering at v0.1.** The wire
  shape and the `.script` text shape are different concerns;
  the latter is speculative ergonomics on the complete typed
  surface (Open question 2).
