# BEAM-facing test veneer (`dreamvm_test` / `DreamVM.Test`)

Status: Retired from the current runtime. The capability axis, the live-VM
virtual clock, and the `dreamvm_test` BIFs below lived in the scheduler and
timer crates that the `dreamvm-core-*` runtime replaced, and were deleted with
them. No VM registers a `dreamvm_test` module today, so `dreamvm_test:*` raises
`undef` everywhere, which is also the production contract the design wanted.
Virtual time survives only as the Rust-side `SimVm`. Reviving the BEAM door
needs two runtime seams first: capability-gated BIF presence in the core BIF
table (ADR 0036's axis) and freeze/advance control over a live VM's clock.
The rest of this document is the design record for that revival. The "Implemented" notes at the end record what
the retired runtime provided, capability-gated per
[ADR 0036](../../decisions/0036-biftable-capability-axis.md).

The testing-experience pillars ([testing-experience.md](testing-experience.md))
have landed their Rust foundations: hermetic in-process clusters (pillar 1),
distribution fault injection (pillar 2), and virtual time with freeze / advance
/ unfreeze / compress (pillar 3). Each pillar's sequencing rule ends the same
way, "the BEAM-facing `dreamvm_test` / `DreamVM.Test` veneer lands *last*,
after the Rust verbs have been dogfooded by our own suites." This document
proposes how that veneer is built.

The veneer is the capstone that makes the three pillars usable from a BEAM-side
test: an Erlang/Elixir test (`ExUnit`, `common_test`, `eunit`) freezes the
clock, partitions a cluster, or advances time with a one-line call and no Rust
in sight. It is a two-sided experience: the same scheduler-owned effects the
Rust API already drives, reached through a BEAM-visible `Module:Function`
surface.

## The core finding: the dispatch primitive already exists

The brief framed the open question as "the primitive it needs: an
Erlang-visible module whose functions dispatch to a Rust implementation (the
inverse of typed imports)." That primitive is already designed and partly
built. It is [native-module-export.md](../native/native-module-export.md), and its
Layer 1 spine is in production today:

- `#[bif(module = "...", name = "...", arity = N)]` registers a Rust function
  under **any** module name; there is no restriction to `erlang` /
  `erts_internal`. `dreamvm-tokenboard` exports `Elixir.ExTokenize`;
  `dreamvm-liveview` exports the `dreamvm_liveview` dispatch module.
- The `dreamvm-liveview` adapter is a complete working instance of exactly the
  shape the veneer needs: a native module (`dreamvm_liveview:mount/3`,
  `handle_event/4`, ...) whose BIFs look a Rust impl up by name in an
  `inventory`-collected `name -> vtable` registry and call it, plus a
  DREAM-shipped Elixir adapter `.beam` (`dreamvm_liveview_adapter.ex`) that
  proxies the Phoenix behaviour callbacks into those BIFs. The app developer
  writes no Elixir.

So the veneer does **not** need a new dispatch mechanism invented for it. It
needs to *apply* native-module-export to the test surface. The three layers map
cleanly:

| native-module-export layer | test-veneer use |
| --- | --- |
| L1: `#[bif]` under the module name (exists) | every `dreamvm_test:*` verb |
| L2: code-server advertisement (`ensure_loaded`/`is_loaded`/`module_info`) | needed so `Code.ensure_loaded?(DreamVM.Test)` and ExUnit guards pass |
| L3: companion `.beam` for closure-minting / behaviour glue (pattern) | `use DreamVM.Test.Cluster` case template; Rust-closure-as-BEAM-fun (pillar 9) |

**Does the LiveView adapter's mechanism generalize, or is a new one needed?**
It generalizes, with one refinement. Two shapes of veneer verb exist, and only
one of them needs the LiveView registry:

1. **Fixed verbs** (pillars 1-3: `freeze`, `advance`, `compress`, `partition`,
   `heal`, `sever`, cluster spawn/kill/restart). These dispatch to
   *scheduler-owned VM state* (the VM's `VirtualClock`, its cluster control),
   not to a user-registered Rust impl. They are **plain `#[bif]` functions**
   that reach the current VM through the `set_current_vm` thread-local the BIF
   layer already installs, exactly as every other stateful BIF does. They are
   *simpler* than LiveView: no `inventory` registry, no `name -> vtable` lookup,
   because there is nothing user-supplied to look up.

2. **User-registered doubles** (pillar 9: "register a Rust test service and call
   it as `DreamVM.Test.rust(:fixture_name, args)`", Rust closures as BEAM funs,
   Rust standing in for a BEAM worker). These *are* the LiveView shape: a
   `dreamvm_test:rust(Name, Args)` BIF looks the registered Rust fixture up by
   name in an `inventory` (or per-VM) registry and calls its erased
   term-in/term-out fn. The LiveView `ViewVtable` + `ViewRegistration` pattern
   ports directly. Closures handed back to BEAM (a Rust `handle_call` override,
   a comparator) use L3's companion-`.beam` closure-minting pattern, again as
   LiveView already does for `%Rendered{dynamic: fun/1}`.

The fixed verbs come first and need only L1 (+ L2 for framework guards). The
double registry is pillar 9's work and reuses LiveView wholesale.

## The one genuinely new problem: capability-gated *presence*

native-module-export.md designs modules that are **always present**; LiveView
and ExTokenize exist in every VM that links their crate. The test veneer's
safety posture is the opposite and is non-negotiable
([testing-experience.md](testing-experience.md), "Safety posture"):

> A production VM boots without it: the `dreamvm_test` module is **absent**, the
> Rust hooks return a typed capability error, and pure-BEAM code cannot observe
> that the surface exists. [...] absent means absent, not disabled.

"Absent" is stronger than "errors when called." On a production VM,
`erlang:function_exported(dreamvm_test, freeze, 0)` must return `false`,
`Code.ensure_loaded?(DreamVM.Test)` must return `false`, and
`dreamvm_test:freeze()` must raise `undef`, indistinguishable from a module
that was never linked. A stray RPC must not be able to freeze or partition a
production cluster.

This is the design contribution the veneer must make, because the current BIF
machinery cannot express it. `BifTable::new()`
(`crates/dreamvm-bif-erlang/src/dispatch.rs`) collects **every**
`inventory`-registered `#[bif]` unconditionally into `by_mfa`. The table is
built per VM (`build_bif_table` runs per `Scheduler`), so the *decision* can be
per VM, but there is currently no way to mark a BIF as conditional, and no
capability input to the constructor.

### Proposed mechanism: a capability tag on the BIF, filtered at table build

Three small pieces, each at an existing seam:

1. **Tag.** `#[bif]` gains an optional `capability = "test"` argument; the
   generated `BifRegistration` carries `capability: Option<&'static str>`
   (`None` for every BIF today, so all existing registrations are unchanged).
   The `dreamvm_test:*` verbs register with `capability = "test"`.

2. **Filter.** `BifTable::new()` keeps its current behaviour (admits only
   capability-`None` BIFs, so a default table has no test surface). A new
   `BifTable::with_capabilities(&["test"])` additionally admits BIFs whose tag
   is in the enabled set. A capability-tagged BIF that is *not* enabled never
   enters `by_mfa`, `entries`, or the arithmetic-classification vector, so it is
   invisible to `function_exported/3`, static-call lowering, and
   `dispatch_resolved_mfa` alike, absent, not disabled.

3. **Thread the capability in at construction.** The VM-construction capability
   (see below) is the single input that decides which set `build_bif_table`
   passes. On a production VM the set is empty and the table is byte-for-byte
   what it is today.

Layer 2's code-server advertisement is populated from the same inventory pass,
so it inherits the filter automatically: an unadmitted module is not advertised,
and `Code.ensure_loaded?/1` answers `false`, which is exactly what a
production ExUnit-shaped guard should see.

### Where the construction capability lives

Pillar 3 already introduced the pattern: `VmRegistries::virtual_clock_capable`,
a flag set at VM construction (`Scheduler::enable_virtual_clock`, the embedded
`VmConfig::virtual_clock_capable(bool)`, `LiveVm::start_with_virtual_clock`),
default off, absent on production. The veneer generalizes this from one flag to
a small **capability set** decided at construction:

- A `VmConfig::test_capabilities(...)` (embedded) / a `TestCapabilities` token
  on the test-VM builders selects which pillars' surfaces the VM carries
  (`clock`, `cluster`, `fault`, `doubles`).
- That set feeds both the existing per-registry gates (the pillar-3
  `virtual_clock_capable` install gate folds into it) **and** the new BIF-table
  capability filter, so "the module is present" and "the scheduler installs the
  effect" are decided by one construction-time input.
- Production `VmConfig` (the `dreamvm-native` embedding path) defaults the set
  empty and never threads a non-empty one, so no test surface reaches the
  production boot path. This preserves the pillar-1 judgment recorded in
  testing-experience.md: do not add a test capability flag to the production
  `VmConfig` for no reachable consumer; here the consumer (the veneer) is
  finally real, so the flag graduates from the `TestCluster`/`TestClock`
  handles to a genuine construction capability, exactly as that judgment
  anticipated.

Whether the capability set is one coarse `test` tag or per-pillar tags
(`clock` / `cluster` / `fault` / `doubles`) is the main open decision. Per-pillar
is more precise (a clock test cannot partition a cluster) and costs only a
larger enum; I lean per-pillar, but it is worth deciding with the first
consumer in hand rather than up front.

## Verb execution: in-VM, not off-thread

A subtlety that makes the veneer *simpler* than the Rust API, worth recording so
it is not missed. The Rust `TestClock` verbs run on the test's own thread and
poke `sched_inbox_notify` to wake the scheduler. The BEAM veneer verbs run **on
the scheduler slot** (they are BIFs invoked by BEAM code), so the scheduler is
already active and no cross-thread wake is needed. `dreamvm_test:advance(30000)`
mutates the VM's `VirtualClock` in the calling process's slot; the timer it
governs expires on a subsequent slot in the same VM. The veneer verbs are a thin
`wants_env` BIF over the same `VmRegistries.virtual_clock` the Rust handle wraps:
one implementation, two doors, as the posture requires.

Cluster and fault verbs (pillars 1-2) are the harder case: their control plane
is *off-VM* orchestration (multiple `DreamNode`s, a `LocalCluster`) that a
single VM's BIF cannot reach directly. That is a reason to veneer them after
pillar 3, and possibly to route them through a control process the test VM owns
rather than a bare BIF. Flagged as an open question, not solved here.

## Which pillar to veneer first

**Pillar 3 (virtual time).** Rationale:

- Narrowest surface and fully self-contained: four verbs
  (`freeze` / `advance` / `unfreeze` / `compress`) over VM-owned state the BIF
  thread-local already reaches. No off-VM orchestration, no user registry.
- The Rust `TestClock` is landed and dogfooded, so the veneer is a second door
  over a proven effect, the lowest-risk way to exercise the whole veneer
  machinery (the capability filter, L1 dispatch, L2 advertisement, the Elixir
  companion) end to end.
- Highest per-test value: every timeout test in every suite. A BEAM-side
  `DreamVM.Test.Clock.freeze()` / `advance(:timer.seconds(30))` is the canonical
  motivating example from the pillar-3 write-up.

Then pillar 9's `DreamVM.Test.rust/2` double registry (which lands the LiveView
registry generalization and the closure-minting companion), then pillars 1-2
(cluster/fault), whose off-VM control plane needs the extra design above.

## Naming and framework integration

Per the naming law (`dreamvm` is the binary and Erlang-visible spelling,
`DREAM` the internal one; testing-experience.md's "One substrate, three doors"):

- `dreamvm_test`, the Erlang-visible native module (the BIF `module =`).
- `DreamVM.Test`, `DreamVM.Test.Clock`, `DreamVM.Test.Cluster`, the Elixir
  namespace, a companion `.beam` (L3) shipped by `dreamvm-test`, providing
  `use DreamVM.Test.Cluster` ExUnit case templates, tags, and async-safe
  setup that delegate to the `dreamvm_test:*` BIFs. Write the companion in the
  language its readers live in and keep framework calls runtime-only so it
  compiles against the pinned toolchain alone, exactly as the LiveView adapter
  does.
- The veneer integrates with ExUnit / common_test / eunit as helpers, hooks, and
  case templates. It does not build a test runner (guardrail).

## Out of scope for this proposal / open decisions

- **No implementation.** This is the primitive the two-sided experience rests
  on; it is reviewed before code.
- **Coarse vs per-pillar capability tags**: lean per-pillar; decide with the
  first consumer.
- **Off-VM cluster/fault control from an in-VM BIF**: likely a test-owned
  control process rather than a bare BIF; designed when pillar 1/2 is veneered.
- **ADR-worthiness.** Adding a capability axis to the BIF table is a
  cross-cutting change to a foundation contract (`BifTable`), not a
  crate-local one; it changes what "a registered `#[bif]`" guarantees about
  presence. Ratified as [ADR 0036](../../decisions/0036-biftable-capability-axis.md)
  (accepted; per-pillar tags, `BifTable::with_capabilities`, one construction-time
  capability set); pillar 3 is its first implementation.

## Implemented for pillar 3

What landed (ADR 0036 + this slice), all capability-gated on `clock`:

- **Capability axis.** `#[bif(capability = "clock")]` -> `capability:
  Option<&'static str>` on `BifRegistration`; `BifTable::with_capabilities`
  gates `by_mfa` while keeping the `BifRef` index space full and stable; a
  construction-time capability set on `SchedulerSeed` (threaded via
  `Vm::enable_test_capability`, `LiveVm::start_with_virtual_clock`) drives both
  the BIF filter, the `virtual_clock_capable` effect install, and the
  `VmRegistries` capability record that `function_exported/3` / `is_builtin/3`
  consult.
- **L1 verbs.** `dreamvm_test:freeze/0`, `advance/1`, `unfreeze/0`, `compress/0`,
  plain BIFs reaching the current VM's `VirtualClock` through the
  `current_or_fallback()` thread-local, running on the caller's slot.
- **L2 advertisement.** `code:ensure_loaded/1` -> `{module, dreamvm_test}` and
  `code:is_loaded/1` -> `{file, preloaded}` on a capable VM (via a small native
  test-module registry the interp's code-service path consults); `{error,
  nofile}` / `false` on production. `module_info/0,1` synthesis is not yet
  needed (no consumer calls it) and is left to the general L2 registry.
- **Companion.** `DreamVM.Test.Clock` (`crates/dreamvm-test/sources/` +
  committed `.beam` fixture, compiled with the pinned `elixirc`, framework-free)
  delegating each verb to `:dreamvm_test`.
- **Acceptance.** `crates/dreamvm-test/tests/beam_veneer.rs`: production absence
  (`function_exported` false, `ensure_loaded` nofile, `undef` on call) and a
  positive end-to-end (the companion freezes/advances a compiled 30 s
  `receive ... after` to fire in ms on a clock-capable VM).

## Implemented for pillar 9 (the `rust/2` door)

The user-registered-double half of pillar 9, capability-gated on `doubles`:

- **The `doubles` capability tag** slots into the ADR-0036 axis with no plumbing
  change: the BIF filter, the `function_exported/3` / `is_builtin/3` checks,
  and the L2 advertisement (`dreamvm_test` is present when `clock` OR `doubles`
  is enabled) already generalize over any tag.
- **Double registry.** `RustDoubleRegistration { name, call }` in `dreamvm-error`
  (`call: fn(&[Term]) -> Result<Term, Exception>`), `inventory`-collected exactly
  like the LiveView `ViewRegistration`; `register_rust_double!(name, fn)` submits
  one; `dreamvm_test:rust/2` looks it up by name (a once-built map) and calls it.
- **Verb.** `dreamvm_test:rust(Name, Args)` (`capability = "doubles"`):
  `badarg` on a non-atom name, a non-list `Args`, or an unregistered name.
- **Companion.** `DreamVM.Test.rust(name, args)` delegating to `:dreamvm_test`.
- **Acceptance.** `beam_veneer.rs`: absence without the capability
  (`function_exported` false, `undef` on call, even though the double is
  registered) and a positive end-to-end (a registered `adder` double called as
  `DreamVM.Test.rust(:adder, [20, 22])` from Elixir, returning `42`).

Deferred (with reasons, not "later"): pillar 9's **closure-minting** (Rust
closures handed back as BEAM funs (native-module-export L3, a distinct harder
capability the `rust/2` data door does not need) and the codec-typed
`#[rust_double]` ergonomic wrapper (raw `&[Term]` doubles work today); the
general inventory-populated native module registry + `module_info` synthesis
(native-module-export L2, lands when a consumer calls it); the `capability` field
on the Env/Process registration kinds (no env/process-shaped tagged verb yet);
pillars 1/2 (cluster, fault) veneers.

## Relationship to existing docs

- [native-module-export.md](../native/native-module-export.md), the dispatch primitive
  (L1 exists, L2/L3 designed). The veneer is its first capability-gated
  consumer; the capability filter proposed here is the increment that doc's
  "always present" modules did not need.
- [testing-experience.md](testing-experience.md), the pillars and the safety
  posture the veneer serves. Pillar 3's landed capability
  (`virtual_clock_capable`) is the seed the construction capability set grows
  from.
