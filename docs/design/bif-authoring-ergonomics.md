# BIF authoring ergonomics and cost calibration

The [NIF ergonomics and cost plan](../plans/nif-ergonomics-and-cost.md) records
the current portfolio boundary and reopen conditions. This document remains the
authority for the authoring decision, implementation status, and analysis.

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
  developer is instantly at home and the compatibility shim can preserve the
  same authoring shape. `name` derives from the fn, `arity` from the signature,
  and `cost` defaults today with advisory physical-work measurement available;
  an
  explicit `#[bif(…)]` survives only as an override for exceptions
  (operators/keywords via `name=`, `wants_env`, dirty scheduling, a pinned
  `cost`). The module binds once per crate (`bif_module!("prim_socket")`,
  crate-level like Rustler's `init!`) because a bare sibling statement cannot
  feed the per-fn attribute (Rust attribute-macro isolation); DREAM's internal
  multi-module crates keep an explicit per-fn `module=` or a `#[bif_module] mod`
  grouping as a lower-priority internal nicety.

- **Cost: a DREAM-native author does not write it in the common case.** The
  landed default applies today. Maintainers can now measure eligible defaults
  and classify checked samples as flat, growing, or indeterminate, but the
  evidence does not derive a reduction cost or alter dispatch. An explicit
  `cost =` is the pin for OTP-parity contracts (trap bounds). Rustler and dirty
  registrations have the stricter policy below.

- **Rustler compatibility is a prioritized on-ramp.** Not a
  "someday/triggered" item. The rationale is adoption: an
  unmodified Rustler NIF crate should *compile and run on DREAM* (a `rustler`-
  named drop-in shim, swapped in by a `[patch]` on the DREAM build) so a team
  can run their suite against DREAM -- for the clustering/clock test
  superpowers -- while keeping BEAM in production during the transition, the
  *same* native code on both runtimes. That targets exactly the audience most
  likely to adopt DREAM (performance-NIF authors). Complete the high-level
  Rustler 0.37 surface, including resources, up to the permanent semantic
  boundaries in the [shim scope](../crates/dreamvm-rustler-shim.md). Exact
  handleless `OwnedEnv` / arbitrary-thread send, retrofitted dirty
  cancellation, and the general C `erl_nif` ABI remain declined.

- **One substrate, two doors.** The module-BIF macro is the machinery; the
  Rustler shim is that same machinery wearing Rustler's names (`#[nif]` lowers
  to `#[bif]`). The ordinary native codec stays authoritative for the DREAM
  SDK; Rustler-specific conversion semantics live in shim-local traits and
  glue. Rustler's copyable, invariant `Term<'call>` requires a safe call-scoped
  handle arena rather than an owned `repr(transparent)` wrapper. Dispatch is
  unchanged, but representation identity is not part of the two-door promise.

- **Sequencing:** the ADR-0036 capability axis and module-level authoring are
  landed. Continue the Rustler completion roadmap and land cost reporting
  before enabling any generated overlay. ADR-worthy: cost provenance and
  compatibility policy, and the module-authoring
  surface's relationship to ADR 0003 (`#[bif]` is *the* surface -- the module
  macro is a pre-processor emitting ordinary `#[bif]`).

## Implementation status

Increment 1 (module-level authoring) landed:

- **Field optionality.** `name` defaults to the fn ident, `arity` derives from
  the signature (cross-checked when declared), and `cost` defaults to `1`.
  `module` stays required -- the one field the signature cannot imply.
- **Executable cost model and complete cold metadata.** Plain,
  environment-aware, and process-aware registrations carry `BifCostModel` plus
  `BifCostMetadata`: `declared_provenance` is `Explicit` when the site wrote
  `cost =` and `Default` otherwise; `charge_owner` distinguishes the
  descriptor-only, body-extra, continuation-extra, and runtime-intercept
  accounting shapes; and `schedule` records normal, dirty-CPU, or dirty-I/O.
  `#[bif]` derives origin and schedule and accepts an exceptional
  `charge_owner = "descriptor" | "body" | "continuation" | "intercept"`
  override. This metadata is cold: runtime accounting does not read it.
  Legacy five-tuple extensions receive the conservative
  explicit/descriptor/normal classification, while the structured extension
  path preserves complete metadata.
- **Construction-time embedded overlay.** Stateless inventory rows, structured
  extensions, process rows, and environment rows resolve against one immutable
  embedded slice before dispatch begins. Exact matching includes the pole, MFA,
  native package, and Rust origin. Only normal, descriptor-owned DREAM defaults
  are eligible; the production slice is empty until a value has separate
  scheduler-semantics review. Cold table views retain the resolution result.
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

Increment 2 added the first advisory measurement slice. The exact assembled
executable exposes a hidden, stateless-only subject bound to census identity,
entry fingerprint, and canonical ETF arguments. A stdlib-only script
interleaves that target with an equal-arity no-op control, rejects incomplete or
noisy `perf` evidence, fits instruction slopes, and emits checksummed evidence
with a flat, growing, or indeterminate classification. It intentionally emits
no reduction recommendation and changes no runtime table. The maintainer
[runbook](../perf/native-cost-calibration.md) defines the boundary.

Not yet implemented: a calibration cost file or generator,
reduction-mapping policy, or type-directed lint (2.6). The Rustler shim landed
subsequently; its remaining completion work lives in the linked scope and
roadmap.

## Purpose

Historically, `#[bif]` required `module`, `name`, `arity`, and `cost` at every
site where Rustler's `#[nif]` required none. The landed authoring increment made
the derivable fields optional and recorded cost provenance. This document now
records that result, the planned measured-calibration program, and the
relationship to the subsequently landed Rustler shim. It was designed on top
of ADR 0036's capability-axis work on the same macro.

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

ADR 0036's optional `capability` field and `BifTable` filter, field optionality,
and `bif_module!` all landed. Their composition follows the original design:
the attribute parser accepts the independent keys, while the grouping macro
can stamp shared `module` and `capability` defaults without replacing the
canonical per-function `#[bif]` surface.

---

## 2. Cost calibration program (centerpiece)

**Status:** cold registration metadata, the first advisory measurement slice,
and the construction-time embedded-overlay resolver are implemented. Exact
eligible stateless defaults can produce checked physical-work evidence, but no
reviewed replacement has been accepted into the production overlay. A
reduction-mapping policy, generated cost artifact, runtime override, lint,
pinned bound marker, and drift gate remain proposed future work.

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

The first implemented step is to stop guessing about physical work: measure it
for a deliberately narrow eligible set while keeping every scheduler-semantic
cost and trap contract under human control.

Before measurement, `dreamvm inspect native-costs --json` provides the
read-only declaration census for the exact executable being studied. The CLI
composition root joins the stateless, process-aware, and environment-aware
link-time inventories; it does not move cross-inventory ownership into a BIF
crate. Rows retain source cost shape and spelling, authoring surface, schedule,
charge owner, package, module path, and conservative calibration disposition.
The report includes recomputable semantic fingerprints and executable/build
provenance, rejects same-pole MFA ambiguity, and explicitly lists interpreter
runtime-intercept and opcode-owned coverage gaps. It invokes no body and has no
runtime overlay or dispatch effect. The hidden measurement subject and
maintainer script consume this discovery seam without widening eligibility.

### 2.2 Where costs come from -- resolution order

The embedded overlay resolves costs while each runtime table is constructed,
in this order:

1. **Explicit-in-source** (`#[bif(cost = ...)]` present) -- **authoritative,
   never overridden.** Covers every OTP-parity contract.
2. **Exact executable-embedded row** -- a reviewed constant keyed by
   registration pole, MFA, native package, and Rust origin. The production
   slice is currently empty. The landed physical-work evidence cannot populate
   it until a separate reduction policy explains the source-backed semantics
   of every value.
3. **Default** -- the macro's fallback constant (`1`) when neither of the above
   applies.

That resolution order applies automatically only to eligible
DREAM-native default registrations. A normal stock-OTP NIF pays the ordinary
call baseline unless its source explicitly calls `enif_consume_timeslice`;
Rustler exposes
that request as `schedule::consume_timeslice`. Silently replacing an
unmodified Rustler NIF's baseline `1` with a larger measured constant changes
BEAM-observable reductions and scheduling. Until a separate compatibility
policy is accepted with differential evidence and an explicit opt-in, Rustler
registrations retain source-compatible baseline `1`, stamped as explicit
compatibility provenance plus descriptor-and-body ownership; the landed
measurement subject refuses them. This forced
`Explicit` is not author measurement evidence. Dirty worker bodies are also
report-only because a descriptor cannot make one Rust function preemptible.
This follows the compatibility constraints in
[`reduction-cost-model.md`](reduction-cost-model.md) and
[`beam-compatibility.md`](../stewardship/beam-compatibility.md).

Step 1-vs-2 is already decidable at the table:
`BifRegistration::cost_metadata.declared_provenance` carries the landed
`DeclaredBifCostProvenance::{Explicit, Default}` discriminator. The same metadata record says
whether the descriptor, body, continuation, or runtime intercept owns charging
and records the declared scheduling class. The resolver fills only normal,
descriptor-owned DREAM `#[bif]` `Default` entries. Stateless inventory rows,
later structured extensions, and both process-context poles receive the same
overlay once; completed slots retain `SourceExplicit`, `EmbeddedOverlay`, or
`SourceDefault` for cold inspection. There is no per-call file or map lookup.

One possible future runtime override is `DREAM_BIF_COST_TABLE=<path>` (or a
`dream.toml [cost]` key) selecting an external artifact for experiments and
host-local recalibration. It does not exist today. If accepted, explicit
source costs must still win: the override would replace layer 2, not layer 1.

### 2.3 Proposed generated cost artifact, blocked on reduction policy

- **Proposed format:** TOML keyed by MFA, one entry per calibrated BIF:
  ```toml
  ["prim_socket:recv/4"]
  cost = 18            # source-reviewed scheduler-semantic value
  source = "<OTP rule or accepted DREAM extension>"
  evidence_sha256 = "<optional advisory work packet>"
  # or, for a growing BIF:
  # shape = "len(arg1)/12 + 3"   # RECOMMENDED, advisory only (see 2.5)
  ```
- **Proposed location:** a single workspace file,
  `crates/dreamvm-bif-traits/cost-calibration.toml`. No such artifact exists
  today. If accepted, it should follow fixture discipline: the generator is
  deterministic, numbers are dated evidence, and no measurement is baked into
  the harness.
- **Proposed compilation:** generate a small const table (or parse the TOML in
  `build.rs`) to produce the landed embedded-row shape. The generated artifact,
  file format, and include mechanism are not selected or implemented.

### 2.4 The landed metric -- advisory `instructions:u` work

Wall time is not host-stable and is barred by project discipline for
regression verdicts. The landed script observes `instructions:u`, fits total
instructions against invocation count, and subtracts the fitted slope of an
equal-arity raw-`Term` no-op. It keeps cycles and task-clock as diagnostics,
sums hybrid-PMU rows, and refuses missing, multiplexed, or noisy counters.

The result is **instructions per checked call as advisory physical-work
evidence**. It is not normalized to a reduction. OTP reductions are semantic:
the ordinary call baseline, explicit `BUMP_REDS` or
`enif_consume_timeslice`, continuations, and trap boundaries are not a
universal instruction unit. The evidence packet therefore always leaves its
descriptor-cost recommendation null.

The hidden subject performs a fixed warmup, invokes the exact linked stateless
shim, accepts only `Return`, and emits deterministic provenance and outcome
checksums. `scripts/native_cost_calibration.py` supplies the interleaving,
three iteration levels, repeated counter collection, control subtraction, and
case-axis classification. It verifies the executable against the census before
and after collection and records normalized CPU, kernel, affinity, perf,
toolchain, build-profile, and target provenance without paths or timestamps.
Its complete fail-closed procedure is in
[`native-cost-calibration.md`](../perf/native-cost-calibration.md).

### 2.5 Fit functions, not just constants

For each eligible BIF, the landed harness accepts maintainer-checked cases over
a named size axis. It then classifies the physical-work evidence:

- **Flat:** checked body-instruction counts stayed within the configured
  relative range.
- **Growing:** body instructions have a positive, stable fit against the named
  work axis.
- **Indeterminate:** the checked cases establish neither shape.

The current harness emits no cost constant or DSL recommendation. A future
policy could use this evidence to prompt a source-backed review, but must not
silently install a proportional charge:
`reduction-cost-model.md` is explicit that a proportional charge changes GC
rooting and yield behavior and "do not add a guessed flat or proportional cost
when the real missing behavior is an asynchronous gather or continuation."
Installing a `len(argN)` charge also requires choosing which arg is the size
driver and retaining it as a GC root -- a semantic decision an author must
make, not a fitter.

The growing classification exposes candidates for the "O(n) work charged as
`cost = 1`" footgun. It is evidence for a source and scheduler-semantics review,
not proof of the charge that review should choose.

### 2.6 Type-directed complexity hint

The macro already inspects argument types (it rejects `Vec<u8>`, distinguishes
borrowed vs owned, `lib.rs:672-679`). A future lint and calibrator can reuse
that inspection to *classify* the size axis: an argument that is `Vec<T>`,
`&[T]`, a `String`/`&str`, or a
list-decoding codec type statically implies likely O(len) in that argument.
Two uses:

1. **Proposed static lint** (no measurement needed): warn when a BIF has a
   collection-typed argument *and* a constant
   `cost`, pointing the author at either a DSL cost or a calibration run. This
   is a `DVM-Lxxx` entry in the existing lint pack -- it composes with that work
   rather than inventing a channel.
2. **Calibration shape prior:** the future harness would vary the collection
   argument to find the slope and default the *recommended shape* to
   `len(<that arg>)`. Calibration would supply coefficient `K`; the type would
   supply the variable.

The proposed type hint would never *set* a cost; it would direct attention and
pick the size axis. A BIF whose real cost is proportional to a non-argument (a
resource's internal length) would be invisible to the type hint and caught only
by 2.5's growing-vs-constant flag -- which is why both are proposed.

### 2.7 The critical guardrail -- OTP-parity trap bounds

Some costs are **contracts**, not per-call estimates: `lists:keyfind/3` at
40000, `lists:member/2` at 64000 cells per activation, `binary_to_list/1`'s
`(reds_left+1)*256` chunk. These decide yield points that OTP-differential
tests observe (`reduction-cost-model.md` "Continuations and latency"). They
must never be touched by calibration and must never trip the drift warning.

Any accepted overlay row must preserve three properties:

1. **They are explicit-in-source** (layer 1), so the overlay must never touch
   them by construction -- the calibrator may only fill eligible `Default`
   entries.
2. **Their charge owner is explicit metadata.** Continuation-backed sites use
   `charge_owner = "continuation"`; synchronous whole-term walks use `"body"`;
   persistent-term and port registrations are `RuntimeIntercept`. They need no
   source-body inference and must remain outside descriptor-only calibration.
3. **For any that *are* written as a `#[bif]` constant and are deliberately
   large bounds, mark them.** Add a future `cost = pinned(N)` spelling (or a
   `#[bif(cost_kind = bound)]` marker) that the drift warning would recognize
   and skip. This would make "this large number is a deliberate trap bound, not
   a mis-estimate" self-documenting and stop the order-of-magnitude warning
   from crying wolf on a legitimately pinned 64000.

**The proposed drift warning** (2.8) would therefore fire only for explicit
costs that are *not* marked as bounds and that measure an order of magnitude or
more away from their source value -- a genuine "your guess was wrong" signal,
never a false alarm on a pinned bound.

### 2.8 Proposed landing stages

0. **Declaration census -- landed:** the executable-specific `dreamvm inspect
   native-costs` report described above is the versioned input-discovery seam. It
   records declarations and exclusions only; it does not manufacture
   measurement evidence.
1. **Advisory work evidence -- landed:** the hidden exact-shim subject and
   `scripts/native_cost_calibration.py` emit checksummed instruction evidence
   and flat/growing/indeterminate classifications for eligible stateless DREAM
   defaults only. They write no artifact and recommend no reduction cost.
   Rustler, dirty, explicit, split-owner, legacy, process, and environment rows
   are refused rather than measured through synthetic contexts.
2. **Reduction policy and report -- proposed:** decide whether any physical-
   work evidence can inform a source-backed descriptor recommendation, define
   drift handling, and only then design a checked cost artifact. This must not
   assume a universal instructions-to-reductions conversion.
3. **Overlay wired** (layer 2 active): eligible DREAM-native `Default`-origin
   costs would read the artifact. Explicit costs would remain unchanged.
   Rustler registrations would remain compatibility-baseline-1 unless the
   separate opt-in compatibility policy above is accepted; dirty worker bodies
   would remain report-only.
4. **Optional drift gate later:** a `just` recipe or CI step that fails when an
   explicit non-bound cost drifts >= an order of magnitude from a fresh
   measurement. Opt-in; a quiet host is required for a trustworthy run, so this
   is a periodic gate, not per-commit.
5. **Auto-regenerate companion last:** a recipe that re-measures and rewrites
   the file in one step, committed as its own numbers-only diff (the
   `docs/perf` commit discipline).

### 2.9 Coverage caveat (stated, not hand-waved)

The landed evidence describes only the checked inputs. It does **not** discover
the worst-case bound a resumable BIF needs to
stay preemptible. A BIF that must yield still needs its trap bound *designed*
against OTP source (layer 1). Physical-work evidence and trap-bound design are
complementary, but the former does not set a fair call charge or safety ceiling.
Never derive a yield bound from a typical-input measurement.

---

## 3. Rustler-compat path status

The pre-implementation assessment that originally occupied this section is
superseded. DREAM now ships the `rustler`-named 0.37 shim: `#[nif]` lowers to
the canonical `#[bif]`, `init!` registers a module-keyed interception, and
`examples/ported-nif` runs one unmodified Rustler source crate on stock BEAM and
DREAM under an ETF differential.

The remaining goal is not an unbounded C-API chase. It is completion of the
high-level Rustler surface under the terminal classification rule in the
[shim scope](../crates/dreamvm-rustler-shim.md) and
[roadmap](../rust-interop/18-rustler-shim-roadmap.md). Resources are required;
the safe call arena, shim-local codec, derives, load transaction, and resource
lifecycle remain implementation work. Exact handleless `OwnedEnv`, coupled
arbitrary-thread worker/send APIs, retrofitted dirty cancellation, and the
general C ABI remain explicit compile-time declines with migration guidance.

The existing same-source oracle is the proof mechanism. A new surface is not
called compatible merely because a similar DREAM type exists; it is complete
only after the Rustler source compiles unchanged and its observable behavior is
compared with stock Rustler.

---

## 4. Recommended sequencing

The capability axis, field optionality, `bif_module!`, and complete cold cost
metadata seam are landed. Continue in independently reviewable slices:

1. Complete the Rustler surface according to its linked roadmap, keeping its
   codec and compatibility policy local to the shim.
2. Extend the landed advisory evidence only when checked subjects can preserve
   the same fail-closed eligibility and provenance boundary.
3. Define the reduction policy before designing or wiring any generated
   overlay for eligible DREAM-native defaults.
   Explicit source costs and trap bounds remain authoritative; Rustler and
   dirty registrations remain report-only under section 2.2.
4. Add the type-directed static lint, optional drift gate, and
   auto-regeneration companion only after the artifact and evidence model are
   reviewable.

## ADR-worthy items

- **Cost provenance and calibration** (candidate ADR, next free after 0036).
  It changes where a scheduling-relevant value originates (from a hand-guessed
  source literal to a measured, checked-in, compiled-in data file with a
  documented resolution order) and introduces a generated committed artifact.
  The landed `instructions:u` harness is advisory physical-work evidence, not
  a chosen reduction ratio. The
  explicit-is-authoritative rule and the trap-bound guardrail are the load-
  bearing invariants worth ratifying.
- **`bif_module!` grouping construct** (candidate ADR, or a section in the
  cost-provenance ADR). It adds a second authoring surface for the canonical
  BIF declaration (ADR 0003 named `#[bif]` *the* surface from v0.2), so the
  relationship to ADR 0003 should be stated: `bif_module!` is a pre-processor
  that emits ordinary `#[bif]`, not a competing surface.
- **Rustler cost-overlay policy** -- ADR-worthy before measured costs may
  replace a stock-compatible default. It must name the explicit opt-in and
  differential evidence because reductions and scheduling are observable.

Field optionality for `arity`/`name` is **not** ADR-worthy: it is an additive
ergonomic change within the existing `#[bif]` surface (ADR 0003) with no
semantic or compatibility consequence.
