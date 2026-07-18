# BIF authoring ergonomics and cost calibration

## Decision (2026-07-18)

The maintainer settled the direction; the detailed analysis below stands, with
these choices made on top of it.

- **Authoring shape: mirror Rustler exactly -- a tiny, all-derived `#[bif]` per
  function, module named once.** Not the "no per-function marker / every `pub
  fn` is a BIF" form. A one-word `#[bif]` per exposed function is *better* DX
  than the marker-free alternative for three reasons: (1) it keeps the BEAM
  surface auditable at a glance (a reader sees exactly which functions cross
  into BEAM; "every pub fn is secretly a BIF" is magic that hurts readability
  and turns a stray `pub fn helper` into an entry point); (2) the marker-free
  form forces a `#[bif_module] mod {…}` wrapper (extra nesting) or unstable
  `#![…]` inner attributes, whereas the per-fn marker keeps functions flat at
  top level; (3) it is character-identical to `#[rustler::nif]`, so a Rustler
  developer is instantly at home and the compat shim is trivial. `name` derives
  from the fn, `arity` from the signature, `cost` is defaulted/calibrated; an
  explicit `#[bif(…)]` survives only as an override for exceptions
  (operators/keywords via `name=`, `wants_env`, dirty scheduling, a pinned
  `cost`). The module binds once per crate (`bif_module!("prim_socket")`,
  crate-level like Rustler's `init!`) because a bare sibling statement cannot
  feed the per-fn attribute (Rust attribute-macro isolation); DREAM's internal
  multi-module crates keep an explicit per-fn `module=` or a `#[bif_module] mod`
  grouping as a lower-priority internal nicety.

- **Cost: the author never writes it in the common case.** Default +
  calibration file fill it; an explicit `cost =` is the pin for the OTP-parity
  contracts (trap bounds). Per section 2 below.

- **Rustler compatibility is a prioritized on-ramp, scoped to the performance
  profile.** Not a "someday/triggered" item. The rationale is adoption: an
  unmodified Rustler NIF crate should *compile and run on DREAM* (a `rustler`-
  named drop-in shim, swapped in by a `[patch]` on the DREAM build) so a team
  can run their suite against DREAM -- for the clustering/clock test
  superpowers -- while keeping BEAM in production during the transition, the
  *same* native code on both runtimes. That targets exactly the audience most
  likely to adopt DREAM (performance-NIF authors). Scope to the common surface
  (`#[nif]`, `init!`, `Env`/`Term`/`Binary`/`Encoder`/`Decoder`/`NifResult`,
  `Atom`/`Error`, the primitive/`Vec`/`String`/tuple codec impls). The long
  tail -- resources, `OwnedEnv`/arbitrary-thread send, dirty-cancellation
  semantics, the C `erl_nif` ABI -- stays an explicit non-goal (ADR 0025).

- **One substrate, two doors.** The module-BIF macro is the machinery; the
  Rustler shim is that same machinery wearing Rustler's names (`#[nif]` lowers
  to `#[bif]`; `Binary`/`Term` are `repr(transparent)` over DREAM's codec types,
  borrows preserved). All compile-time -- zero runtime cost; dispatch is
  unchanged.

- **Sequencing:** after the ADR-0036 capability axis (landed). Order: (1)
  module-level `#[bif]` derive + `bif_module!` + `cost_origin`; (2) cost
  calibration file/harness (section 2); (3) the Rustler common-profile shim on
  top of (1). ADR-worthy: cost provenance/calibration, and the module-authoring
  surface's relationship to ADR 0003 (`#[bif]` is *the* surface -- the module
  macro is a pre-processor emitting ordinary `#[bif]`).

## Implementation status

Increment 1 (module-level authoring) landed:

- **Field optionality.** `name` defaults to the fn ident, `arity` derives from
  the signature (cross-checked when declared), and `cost` defaults to `1`.
  `module` stays required -- the one field the signature cannot imply.
- **`cost_origin`.** `BifRegistration` carries a `CostOrigin` (`Explicit` when
  the site wrote `cost =`, `Default` otherwise). The cost-calibration overlay
  (increment 2) fills only `Default` entries; an `Explicit` cost is
  authoritative and never overridden, keeping the OTP-parity trap bounds safe.
- **`bif_module!`.** A function-like macro that stamps its header's `module`
  (and optional `capability`) onto each contained `#[bif]` attribute lacking
  that key, then re-emits the items for the ordinary `#[bif]` attribute macro.
  It is a *pre-processor*, not a second surface: ADR 0003 keeps `#[bif]` as
  *the* canonical BIF surface, and every function that becomes a BIF still
  carries an explicit `#[bif]` (a bare `fn` in the block stays a plain fn), so
  the BEAM surface remains auditable. A per-fn key overrides the header. The
  block form is the section-1.3 function-like block for multi-module crates. A
  statement form `bif_module!("mod");` also landed: it emits a crate-root
  `const __BIF_MODULE`, and a module-less `#[bif]` defaults to
  `module = crate::__BIF_MODULE`. This composes through the fixed const name (a
  convention), not by the attribute reading the statement -- each `#[bif]` bakes
  its own module at its own expansion, sidestepping the proc-macro
  attribute-isolation and global-inventory-scoping walls that ruled out a
  statement feeding the attribute directly. It is the native twin of the Rustler
  shim's `init!` + `__DREAM_RUSTLER_MODULE`, so a DREAM-native single-module
  crate reads character-for-character like its Rustler counterpart.

Not in increment 1: the cost-calibration file/harness (section 2), the
type-directed lint (2.6), and the Rustler shim (section 3).

## Purpose

`#[bif]` requires four fields at every site -- `module`, `name`, `arity`,
`cost` -- where a Rustler `#[nif]` requires none. Three of the four are
derivable or guessed today, and the fourth (`cost`) is guessed badly: it is a
round-number constant at almost every site with no measured basis. This
document proposes making the derivable fields optional, replacing guessed
costs with a measured calibration program, and assessing how close DREAM can
get to Rustler-familiar authoring. It composes with -- and lands after -- the
capability-axis work on the same macro (ADR 0036).

## Measured baseline

Numbers below are from the current workspace (`crates/`, excluding the macro
crate's own doc/test noise, `xtask`, and `tests/`). They differ from the
figures quoted at kickoff (1112 sites / 128 files); the real shipped surface
is roughly a fifth of that. The proportions the kickoff described hold exactly;
only the absolute size is smaller.

- **~230 real `#[bif]` definitions across ~28 files.** (`cost =` field count is
  the reliable site counter because every site has exactly one; multi-line
  attributes make a raw `#[bif(` line count undercount.)
- **Cost is a constant at ~96% of sites; ~33% are literally `cost = 1`.**
  Distribution of the constants: `1`x77, `5`x38, `3`x20, `10`x19, `2`x17,
  `20`x16, `100`x11, then a round-number tail (`200`, `80`, `50`, `4`, `0`,
  `60`, ...). This is a histogram of guesses, not measurements.
- **The cost DSL is effectively unused in shipped BIFs.** Only ~9 sites use a
  `cost = "..."` string, and the macro's own source notes that the shipped BIF
  crates use none (`lib.rs` ~872: "none exist in current BIF crates; they are
  doc/test-only"). The O(n) fairness charges that `reduction-cost-model.md`
  documents (`length/1`, `++/2`, `binary_to_list/1`, the `lists` trap bounds)
  are implemented through body-reported `extra_reductions` and
  scheduler/continuation intercepts, **not** through the descriptor DSL. The
  DSL is a paved but empty road.
- **`name` equals the fn name at ~90% of sites.** The override population is
  small and well-defined: BEAM operators/keywords (`name = "!"`, `+`, `-`),
  CamelCase C-NIF names the wrapper expects (zstd's `getDictId_fromCDict_nif`),
  and arity-decorated Rust idents (`fn bif_udp_recv_2` with `name = "recv"`,
  which exist only because the macro derives `<fn>_inner`/`_cost`/`_bif`/`_shim`
  and `<FN>_BIF`/`_MODULE`/`_NAME`/`_ARITY` from the fn ident and those must be
  unique across the same-name/different-arity pair).
- **Files are one BEAM module each, near-universally.** Of ~28 files, only
  `dreamvm-bif-file/src/ops.rs` (3 modules) and two `dreamvm-bif-erlang` files
  (`process.rs`, `lifecycle.rs`, 2 each) mix modules.
- **`arity` is fully derivable at expand time.** `expand_bif`
  (`lib.rs:534-541`) already computes `expected_param_count` from the declared
  `arity` plus the known execution form and rejects a mismatch. The inverse is
  trivial: `arity = param_count - form_adjustment`, where `form_adjustment` is
  `2` for `wants_process`, `1` for `wants_env` or `dirty`, `0` otherwise -- all
  known from the same attribute the macro is already parsing.

The conclusion the numbers force: `arity` and `name` carry almost no
information the macro does not already have, `module` is one string repeated
per file, and `cost` is the only field that carries real information, but the
information it carries today is fictional.

---

## 1. Field optionality

The three structural fields become optional; the fourth (`cost`) is handled by
section 2. All four remain *accepted* -- this is additive, no site must change.

### 1.1 `arity` -- derive, keep as optional cross-check

Make `arity` optional. When absent, derive it from the signature:

```
arity = user_fn.sig.inputs.len() - form_adjustment
form_adjustment = 2 if wants_process
                  1 if wants_env or schedule.is_dirty()
                  0 otherwise
```

When present, keep the *existing* equality check (`lib.rs:542`) but reverse its
role: instead of "declared arity vs derived param count," it becomes "declared
arity vs derived arity" -- an assertion the author can keep for documentation or
to catch a signature edit that silently changes the BEAM arity. This preserves
every current error message and adds no failure mode.

Feasibility is not in question: the derivation is the same arithmetic the macro
runs today, read the other direction. The only subtlety is ordering -- the form
flags (`wants_process`, `wants_env`, `schedule`) must be parsed before arity is
derived, which they already are (`parse_bif_args` collects all keys, then
`expand_bif` reads them).

**Tradeoff.** Deriving arity removes a redundant number but also removes a
place a reader sees the BEAM arity at a glance. Mitigation: the generated
`<FN>_ARITY` const and the `BifDeclaration` still carry it, and
`register_nif_interception!` still lists `<FN>_BIF` -- the MFA stays auditable at
the registration site and via `cargo xtask surface-inventory`. Net: keep the
override for authors who want the inline assertion; default to derived.

### 1.2 `name` -- default to the fn name, keep the override

Make `name` optional, defaulting to `orig_name.to_string()`. Keep `name = "..."`
for the three override populations above. This is safe because the generated
item idents (`<FN>_BIF`, the `_inner`/`_cost`/`_shim` fns, `<FN>_MODULE/NAME/
ARITY`) all derive from the **fn ident**, never from the BEAM name
(`lib.rs:776-779`). Defaulting the BEAM name therefore does not touch the
`register_nif_interception!` constant list or any generated symbol -- the
arity-decorated fns (`bif_udp_recv_2`) keep `name = "recv"` and everything else
keeps working.

Which population keeps an explicit `name`, and why:

- **Operators / non-identifier BEAM names** (`!`, `+`, `-`, `++`): not valid
  Rust idents, so the fn cannot be named after them.
- **C-NIF CamelCase names** (`getDictId_fromCDict_nif`): the wrapper's
  `load_nif` surface dictates the exact string; the Rust fn is conventionally
  snake_case.
- **Arity-decorated idents** (`bif_udp_recv_2`, `bif_ps_recvmsg_5`): two BIFs
  share a BEAM name but differ in arity, so the fn idents must differ to keep
  the generated symbols unique; the BEAM name is then explicit on both.

**Tradeoff.** The default couples the fn name to the BEAM contract -- renaming
the Rust fn silently renames the BIF. This is the same coupling Rustler has and
is desirable for the 90% where they should match; the 10% that must not match
already carry an explicit `name` for an independent reason, so the coupling
never bites them. A `cargo xtask` lint could optionally warn when an explicit
`name` is redundant (equals the fn name and the fn ident is a plain
identifier), steering the redundant sites to drop it.

### 1.3 `module` -- a grouping block, not a per-fn default

`module` cannot default per-fn: nothing in the signature implies it, and a
proc-macro attribute cannot read the enclosing `mod` or file. The one-module-
per-file reality (section-0 measurement) makes a *grouping* construct the right
shape.

**Recommended construct: a `bif_module!` block that stamps defaults onto the
`#[bif]` attributes it contains, then hands the items to the ordinary `#[bif]`
expander.**

```rust
bif_module! {
    module: "prim_socket",
    // optional shared fields the block can stamp (see composition note):
    // capability: net,
    fn recv(...) -> ... { ... }          // #[bif] applied by the block
    #[bif(module = "prim_gen")]          // explicit override still wins
    fn other(...) -> ... { ... }
}
```

Mechanism, and why it respects the proc-macro model: `bif_module!` is a
*function-like* proc-macro (it receives the whole brace-group as tokens, unlike
an attribute macro which sees only its item). It does **not** re-implement
`#[bif]`. It walks the contained items, and for each one that carries a `#[bif]`
attribute without a `module` key, it splices `module = "prim_socket"` into that
attribute's token list; then it emits the items unchanged for the normal
`#[bif]` attribute macro to expand in the ordinary way. A per-fn `module = ...`
present in the source is left untouched, so the two-or-three mixed-module files
keep working by writing the explicit key on the outliers.

Auditability is preserved: the MFA is still written per fn (the module is
hoisted, not hidden), still greppable once the block header is in view, and the
generated `BifDeclaration`/`<FN>_BIF` constants are identical to the un-grouped
form. A `cargo xtask surface-inventory` row is unchanged.

**Alternatives considered and rejected:**

- *Inner attribute `#![bif_module("...")]` on an inline `mod`.* Proc-macro
  inner attributes on modules are unstable; rejected on toolchain grounds.
- *Extend `register_nif_interception!` to carry the module.* That macro runs at
  link time over already-expanded registrations; it cannot reach back and stamp
  lexical `#[bif]` attributes. Wrong layer.
- *A derive/attribute on the `mod` item that rewrites children.* An attribute
  macro on `mod foo { ... }` *can* see its children, and is a viable variant of
  the recommended approach. `bif_module!` is preferred only because it does not
  force the BIFs into a named submodule and reads as a declaration, not a
  transformation. If a named submodule is already present, the `mod`-attribute
  form is an acceptable equivalent.

**Tradeoff.** The block adds one nesting level and a second macro to learn. It
pays for itself only in the large single-module files (`dreamvm-bif-erlang`
carries the bulk); it is not worth forcing on a file with three BIFs. Keep it
**opt-in**: `module = "..."` per fn stays fully supported, and `bif_module!` is
a convenience for dense files. This is the lowest-value item in the proposal
and should land last (section 4).

### Composition with the capability axis (ADR 0036)

Slot3 is adding an optional `capability` field to `#[bif]` and a `BifTable`
capability filter. Field optionality composes cleanly: `parse_bif_args` already
accepts keys in any order with a catch-all, so adding `capability` and making
`arity`/`name` optional are independent edits to the same parser. The
`bif_module!` block is an *asset* to that work: a block that can stamp a shared
`module` can stamp a shared `capability` in the same pass (a whole socket
module is `capability: net`), removing that repetition too. The block's stamping
list should be written to hoist any block-level default key, not `module`
alone, so the two features reinforce rather than collide. **Land order:
capability axis first (in flight), then field optionality, then `bif_module!`.**

---

## 2. Cost calibration program (centerpiece)

### 2.1 The problem restated in the model's terms

`reduction-cost-model.md` is explicit that a charge must be *source-backed* --
derived from OTP's `BUMP_REDS`/`BUMP_ALL_REDS` rules, not guessed from result
size, and never invented where OTP charges only the call baseline. The shipped
`#[bif] cost = N` constants violate the spirit of that discipline in the other
direction: they are neither source-backed nor measured. A `cost = 5` is a
number someone felt was "a bit more than a call." Two failure modes follow:

1. **Silent unfairness.** A BIF that does O(n) work charged `cost = 1` lets a
   process do unbounded work per reduction, exactly the footgun the model warns
   about -- and nothing detects it, because the DSL that would express the
   proportional charge is unused (section-0 finding).
2. **Meaningless precision.** `cost = 5` vs `cost = 3` implies a 1.67x work
   ratio the author never measured. Scheduling decisions ride on noise.

The fix is to stop hand-authoring the typical-case number and **measure it**,
while keeping the small set of costs that are *contracts* (trap bounds) under
human control.

### 2.2 Where costs come from -- resolution order

Costs resolve at **`BifTable::new`** (the walk over inventory `BifRegistration`s
-- the same seam ADR 0036's capability filter lives at), in this order:

1. **Explicit-in-source** (`#[bif(cost = ...)]` present) -- **authoritative,
   never overridden.** Covers every OTP-parity contract.
2. **Calibration file** -- a checked-in, MFA-keyed data file compiled into the
   binary, supplying a measured constant (or, for a growing BIF, a recommended
   proportional shape; see 2.5).
3. **Default** -- the macro's fallback constant (`1`) when neither of the above
   applies.

To make step 1-vs-2 decidable at the table, `BifRegistration` gains a
`cost_origin` discriminator (a `bool cost_explicit` is enough, an enum is
clearer): the macro sets it `Explicit` when the site wrote `cost = ...` and
`Default` when it did not. The overlay fills only `Default` entries. This is a
one-field addition next to the `capability` field slot3 is already adding, and
touches the same struct in `dreamvm-error`.

Runtime override: a `DREAM_BIF_COST_TABLE=<path>` (or a `dream.toml [cost]`
key) replaces the compiled overlay with an external file, for experiments and
for a host that wants to re-calibrate without a rebuild. Explicit source costs
still win over an external file -- the override replaces layer 2, not layer 1.

### 2.3 The calibration file

- **Format:** TOML keyed by MFA, one entry per calibrated BIF:
  ```toml
  ["prim_socket:recv/4"]
  cost = 18            # measured constant, in reductions
  # or, for a growing BIF:
  # shape = "len(arg1)/12 + 3"   # RECOMMENDED, advisory only (see 2.5)
  # basis = "instructions:u ratio vs one-reduction, host X, 2026-07-18"
  ```
- **Location:** a single workspace file, `crates/dreamvm-bif-traits/
  cost-calibration.toml` (beside the type that owns `BifRegistration`'s cost
  fields), force-added like the `.beam` fixtures. It is committed **without** a
  measurement is baked into any harness -- same discipline as `docs/perf`
  numbers: the generator is deterministic, the numbers are dated evidence.
- **Compiled in:** a small `include!`-generated const table (produced by the
  generator, or a `build.rs` that parses the TOML into a `&[(Mfa, Cost)]`), so
  no file IO at BIF-dispatch time and no per-call lookup cost -- the overlay is
  applied once at `BifTable::new`.

### 2.4 The metric -- `instructions:u`, normalized to one reduction

Wall time is not host-stable and is barred by project discipline for
regression verdicts (hardware counters only). The calibration metric is
`instructions:u`, which the existing `scripts/perf-counters.sh` already reports
as "deterministic to ~0.02% under load" (`quiet-host-measurement.md`).

Define the unit:

```
one_reduction := instructions:u of a single plain interpreted call step
                 (a CallOnly into a trivial BEAM fn), measured on the SAME
                 host, in the SAME run, as the BIF under test.
cost_raw(bif) := round( instr_u(bif_body over the sample input)
                        / instr_u(one_reduction) )
```

Because `cost_raw` is a **ratio measured on one host in one run**, it inherits
the governor- and host-consistency the perf runbook already relies on: the
absolute instruction count varies across hosts, the ratio does not. This is the
same reasoning that makes the DREAM/C-BEAM ratio comparable across the
powersave-locked box's measurements.

The harness is dedicated and **not** run per-commit: a new
`cargo xtask calibrate-costs` (sibling to the `gen-*-oracle` family), or a
criterion-driven bench that emits ratios. It exercises each BIF through a
minimal driver that isolates the body from dispatch overhead (subtract a
`noop`-BIF baseline the same way boot cost is subtracted in the cross-VM
counter rules).

### 2.5 Fit functions, not just constants

For each BIF, the harness exercises it across a range of input sizes (the
type-directed shape in 2.6 picks the size axis). Then:

- **Flat** (`instr_u` roughly constant across sizes): emit a measured
  `cost = N` constant into the file. Silent overlay is safe.
- **Growing** (`instr_u` scales with input size): the harness fits the slope
  and emits a **recommended DSL string** (`shape = "len(argN)/K + C"`) plus the
  fitted coefficient -- but as *advice in the report and file*, not a silent
  install. The calibrator must not silently install a proportional charge:
  `reduction-cost-model.md` is explicit that a proportional charge changes GC
  rooting and yield behavior and "do not add a guessed flat or proportional
  cost when the real missing behavior is an asynchronous gather or
  continuation." Installing a `len(argN)` charge also requires choosing which
  arg is the size driver and retaining it as a GC root -- a semantic decision an
  author must make, not a fitter. So: **constants overlay silently; slopes are
  advised and an author lands them.**

This empirically catches the "O(n) work charged as `cost = 1`" footgun: any BIF
whose calibration comes back *growing* while its source cost is a constant is
flagged loud in the report. That is the single highest-value output of the
whole program -- it turns an invisible fairness bug into a build-time finding.

### 2.6 Type-directed complexity hint

The macro already inspects argument types (it rejects `Vec<u8>`, distinguishes
borrowed vs owned, `lib.rs:672-679`). Reuse that inspection to *classify* the
size axis: an argument that is `Vec<T>`, `&[T]`, a `String`/`&str`, or a
list-decoding codec type statically implies likely O(len) in that argument.
Two uses:

1. **Static lint** (cheap, ships with field-optionality, no measurement
   needed): warn when a BIF has a collection-typed argument *and* a constant
   `cost`, pointing the author at either a DSL cost or a calibration run. This
   is a `DVM-Lxxx` entry in the existing lint pack -- it composes with that work
   rather than inventing a channel.
2. **Calibration shape prior:** the harness varies the collection argument to
   find the slope, and defaults the *recommended shape* to `len(<that arg>)`.
   Calibration supplies the coefficient `K`; the type supplies the variable.

The type hint never *sets* a cost; it directs attention and picks the size
axis. A BIF whose real cost is proportional to a non-argument (a resource's
internal length) is invisible to the type hint and is caught only by 2.5's
growing-vs-constant flag -- which is why both exist.

### 2.7 The critical guardrail -- OTP-parity trap bounds

Some costs are **contracts**, not per-call estimates: `lists:keyfind/3` at
40000, `lists:member/2` at 64000 cells per activation, `binary_to_list/1`'s
`(reds_left+1)*256` chunk. These decide yield points that OTP-differential
tests observe (`reduction-cost-model.md` "Continuations and latency"). They
must never be touched by calibration and must never trip the drift warning.

Three properties keep them safe:

1. **They are explicit-in-source** (layer 1), so the overlay never touches them
   by construction -- the calibrator only fills `Default` entries.
2. **They live in continuation/intercept code, not `#[bif] cost =`** today, so
   they are not even in the calibration file's key space.
3. **For any that *are* written as a `#[bif]` constant and are deliberately
   large bounds, mark them.** Add a `cost = pinned(N)` spelling (or a
   `#[bif(cost_kind = bound)]` marker) that the drift warning recognizes and
   skips. This makes "this large number is a deliberate trap bound, not a
   mis-estimate" self-documenting, and stops the order-of-magnitude warning from
   crying wolf on a legitimately-pinned 64000.

**The drift warning** (2.8) therefore fires only for explicit costs that are
*not* marked as bounds and that measure an order of magnitude or more away from
their source value -- a genuine "your guess was wrong" signal, never a false
alarm on a pinned bound.

### 2.8 Where it lands -- staged

1. **Advisory report first** (`cargo dreamvm calibrate-costs` /
   `cargo xtask calibrate-costs`): prints, per BIF, measured cost, source cost,
   growing-vs-constant verdict, and the drift warning. Writes the calibration
   file. Changes nothing at runtime until the file is wired in. Lands after the
   overlay seam (2.2) so its output has a consumer.
2. **Overlay wired** (layer 2 active): `Default`-origin costs read the file.
   Explicit costs unchanged.
3. **Optional drift gate later:** a `just` recipe or CI step that fails when an
   explicit non-bound cost drifts >= an order of magnitude from a fresh
   measurement. Opt-in; a quiet host is required for a trustworthy run, so this
   is a periodic gate, not per-commit.
4. **Auto-regenerate companion last:** a recipe that re-measures and rewrites
   the file in one step, committed as its own numbers-only diff (the
   `docs/perf` commit discipline).

### 2.9 Coverage caveat (stated, not hand-waved)

Calibration tunes for the inputs the harness exercises -- typical sizes. It does
**not** discover the worst-case bound a resumable BIF needs to stay
preemptible. A BIF that must yield still needs its trap bound *designed* against
OTP source (layer 1), then measured only to confirm the typical-case constant.
Calibration and trap-bound design are complementary: the former sets the fair
per-call charge, the latter sets the safety ceiling. Never derive a yield bound
from a typical-input measurement.

---

## 3. Rustler-compat path assessment

### 3.1 The measured gap

The `ported-nif` example is the evidence: the same four functions
(`checksum/1`, `noop/0`, `scale/2`, `tag/2`) are written for Rustler and for
DREAM. The bodies are **character-for-character identical** across
`native/rustler/src/lib.rs` and `native/dream/src/lib.rs`. Every difference is
in the attribute and the registration, not the code:

| Concern | Rustler | DREAM today | After section 1 |
| --- | --- | --- | --- |
| Attribute | `#[rustler::nif]` | `#[bif(module,name,arity,cost)]` | `#[bif]` + module from block/one key |
| Borrowed binary | `Binary<'_>` | `&[u8]` | same |
| Owned binary | `OwnedBinary`/`Binary` | `Bytes` | same |
| Owned list | `Vec<i64>` | `Vec<i64>` | same |
| String | `String` | `String` | same |
| Tuple return | `(String, i64)` | `(String, i64)` | same |
| Fallible | `NifResult<T>` | `Result<T, Exception>` | same |
| Registration | `rustler::init!("Mod")` | `register_nif_interception! + *_BIF list` | same |

DREAM's codec already accepts owned **or** borrowed args (`&[u8]` and
`Vec<i64>` both decode in the example), which is exactly Rustler's
`Decoder`-for-owned / `Binary`-for-borrowed split. This is why the bodies match:
the type-directed decode/encode surface is already ~80% API-shaped like
Rustler's. The remaining friction for the common case is entirely the four
required attribute fields -- **which section 1 removes.** After section 1 a
DREAM BIF reads:

```rust
#[bif]                      // module from the enclosing bif_module! or one key
fn checksum(binary: &[u8]) -> u64 { ... }   // body identical to Rustler
```

which is one token off Rustler's `#[rustler::nif]`.

### 3.2 Three framings, three decisions

- **Rustler-FAMILIAR authoring (do now, cheap).** Section 1 gets the
  authoring experience to "one attribute, identical body, one registration
  block." No compatibility promise, no `rustler`-named types -- an author who
  knows Rustler is immediately productive because the concepts map one-to-one
  (the `README` table already teaches the mapping). **This is the recommended
  target and it is a byproduct of section 1, not extra work.**

- **Common-case compat SHIM (triggered, not now).** A `rustler`-named facade
  crate that re-exports DREAM types under Rustler's names so an *unmodified*
  Rustler source file compiles against DREAM:
  - `rustler::nif` attribute -> forwards to `#[bif]` (needs module inference,
    which `rustler::init!("Mod")` supplies at the registration site -- the shim
    can thread the module from `init!` into the attribute expansion the way
    `bif_module!` does).
  - `rustler::Binary<'a>` -> newtype over `&[u8]`; `Encoder`/`Decoder` ->
    `Encode`/`Decode`/`DecodeRef`; `NifResult<T>` -> `Result<T, Exception>`;
    `Term`/`Env` for the call-scoped subset -> `EnvOps`.
  - **Size estimate:** the 80% surface (the ported-nif surface plus
    `rustler::init!`, `Atom`, `Error`, primitive/`Vec`/`String`/tuple
    `Encoder`/`Decoder` impls, `Binary`/`OwnedBinary`) is a **small crate,
    ~600-1000 LoC of mostly-mechanical re-exports and trait forwards**, plus a
    thin `nif`/`init!` proc-macro pair that lower to `#[bif]` +
    `register_nif_interception!`. It is bounded because the hard parts are
    *excluded* (below).
  - **This is a TRIGGERED decision:** build it when real porting demand appears
    (someone with a Rustler NIF they want to run unmodified), not speculatively.
    ADR 0025's curated-over-compat posture means the shim is justified by
    demand, not by principle.

- **"Any Rustler crate unmodified" (non-goal).** The long tail is a forever-
  chase and conflicts with ADR 0025:
  - **Resources** (`ResourceArc<T>`/`Resource`): DREAM has `Resource<T>` +
    `#[resource]`, but lifecycle, destructor timing, and `enif_keep/release`
    semantics differ; a source-compatible mapping is real design, not a
    re-export.
  - **Process-independent / arbitrary-thread env** (`OwnedEnv`, arbitrary-
    thread `enif_send`): the `README` already documents these have *no*
    API-compatible replacement -- model as a native process + mailbox. Cannot be
    shimmed.
  - **Dirty scheduling nuances:** DREAM's `dirty_cpu`/`dirty_io` take a trailing
    `CancelToken` and require cooperative cancellation checks; Rustler's
    `schedule = "DirtyCpu"` has no cancellation contract. Source that assumes
    uncancellable dirty work needs a code change.
  - **The C `erl_nif` ABI / dynamic `.so` loading:** out of scope by
    construction -- DREAM links native code into the executable and does not load
    a `.so` (`README`, "Differences that need a design change").

### 3.3 Recommendation

Ship **Rustler-familiar authoring now** (it falls out of section 1). **Hold the
common-case shim as a triggered decision** with the ~600-1000 LoC estimate and
the excluded long-tail named above, so when demand arrives the scope is already
bounded. **Decline "any crate unmodified"** as a standing non-goal consistent
with ADR 0025.

---

## 4. Recommended sequencing

Implementation lands **after** slot3's capability-axis work on the same macro
(ADR 0036), which is in flight now.

1. **Field optionality: `arity` derive + `name` default** (one macro change,
   the `cost_origin` field arrives with it since section 2 needs it). Additive,
   no site churn, immediately delivers Rustler-familiar authoring for the
   common shape.
2. **Cost calibration seam:** `cost_origin` discriminator + `BifTable::new`
   overlay + calibration-file plumbing (layers 2/3 of the resolution order).
   The `pinned(N)`/`cost_kind = bound` marker for trap bounds lands here.
3. **Calibration harness:** `cargo xtask calibrate-costs`, the metric, the
   fit/flag logic, the type-directed size axis. Advisory report first; wire the
   overlay once the file exists.
4. **Type-directed static lint** (`DVM-Lxxx`): constant-cost-on-collection-arg
   warning, into the existing lint pack.
5. **`bif_module!` grouping block** (lowest value; the dense `bif-erlang`
   files benefit, small files do not). Land last.
6. **Later / triggered:** the drift gate (2.8.3), the auto-regenerate companion
   (2.8.4), and -- on real porting demand -- the `rustler` common-case shim.

## ADR-worthy items

- **Cost provenance and calibration** (candidate ADR, next free after 0036).
  It changes where a scheduling-relevant value originates (from a hand-guessed
  source literal to a measured, checked-in, compiled-in data file with a
  documented resolution order), introduces a generated committed artifact, and
  commits to `instructions:u`-ratio as the calibration metric. The
  explicit-is-authoritative rule and the trap-bound guardrail are the load-
  bearing invariants worth ratifying.
- **`bif_module!` grouping construct** (candidate ADR, or a section in the
  cost-provenance ADR). It adds a second authoring surface for the canonical
  BIF declaration (ADR 0003 named `#[bif]` *the* surface from v0.2), so the
  relationship to ADR 0003 should be stated: `bif_module!` is a pre-processor
  that emits ordinary `#[bif]`, not a competing surface.
- **`rustler` common-case shim** -- ADR-worthy **only when triggered** by real
  porting demand; the trigger, the ~600-1000 LoC bound, and the excluded long
  tail (resources, `OwnedEnv`, dirty cancellation, the C ABI) are recorded here
  so the future ADR starts from a bounded scope.

Field optionality for `arity`/`name` is **not** ADR-worthy: it is an additive
ergonomic change within the existing `#[bif]` surface (ADR 0003) with no
semantic or compatibility consequence.
