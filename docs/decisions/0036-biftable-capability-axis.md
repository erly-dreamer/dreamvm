# 0036: Capability-gated BIF presence (the BifTable capability axis)

Status: Accepted; implementation retired. The capability axis and its first
consumer were deleted with the scheduler that hosted them; see
`docs/design/testing/beam-test-veneer.md` for the current state.
Date: 2026-07-18

Relates to: ADR 0003 (the `#[bif]` macro is the canonical BIF surface),
`docs/design/native/native-module-export.md` (the Erlang-visible-module-backed-by-Rust
primitive), `docs/design/testing/beam-test-veneer.md` (the first consumer),
`docs/design/testing/testing-experience.md` (the safety posture this serves).

## Context

The BEAM-facing test veneer (`dreamvm_test` / `DreamVM.Test`,
[beam-test-veneer.md](../design/testing/beam-test-veneer.md)) exposes the
testing-experience pillars to BEAM-side tests through native-module-export:
Erlang-visible `dreamvm_test:*` functions backed by Rust `#[bif]`
implementations. Its non-negotiable safety posture
([testing-experience.md](../design/testing/testing-experience.md)) is that a production
VM boots **without** the surface ("absent means absent, not disabled"):

- `erlang:function_exported(dreamvm_test, freeze, 0)` returns `false`;
- `code:ensure_loaded(dreamvm_test)` / `Code.ensure_loaded?/1` answer as for a
  missing module;
- `dreamvm_test:freeze()` raises `undef`,

all indistinguishable from a module that was never linked. A stray RPC must not
be able to freeze or partition a production cluster.

The current BIF machinery cannot express this. `#[bif]` submits a registration
through `inventory`, and `BifTable::new()`
(`crates/dreamvm-bif-erlang/src/dispatch.rs`) collects **every** registration in
every linked crate unconditionally into `by_mfa`. There is no way to mark a
registration as conditional and no capability input to the table constructor. A
`dreamvm_test` module built this way would be present in every VM: exactly the
outcome the posture forbids.

Two properties make a clean solution reachable. The BIF table is already built
**per VM** (`build_bif_table` runs per `Scheduler`), so the decision can be
per VM. And pillar 3 already established the pattern for a construction-time test
capability: `VmRegistries::virtual_clock_capable`, a flag set at VM construction
(default off, absent on production) that gates whether the scheduler installs the
virtual clock.

The narrower alternative (register the BIFs unconditionally and have each body
return a capability error on a non-test VM) fails the posture. "Errors when
called" is observably not "absent": `function_exported/3` would return `true`,
`Code.ensure_loaded?/1` would succeed, and the module's mere presence is the
attack surface the posture removes. Absence must be structural, not behavioural.

## Decision

Add a **capability axis to the BIF table**: a `#[bif]` may declare a capability
tag, and a registration whose tag is not enabled for a given VM never enters that
VM's table: it is absent to introspection, static-call lowering, and dynamic
dispatch alike.

1. **Tag.** `#[bif]` gains an optional `capability = "<tag>"` argument. The
   generated registration carries `capability: Option<&'static str>`, `None` for
   every existing BIF. A `None` registration is unconditional, exactly as today;
   the default path is byte-for-byte unchanged.

2. **Filter the resolution map, keep indices stable.** `BifTable::new()` admits
   only `capability == None` registrations into `by_mfa`; a new
   `BifTable::with_capabilities(enabled)` additionally admits registrations whose
   tag is in `enabled`. `by_mfa` is the name->`BifRef` map that `call_ext`
   lowering (`BifResolver`) and `erlang:function_exported/3` consult, so a
   tagged-but-not-enabled BIF is unresolvable: structurally absent, not
   disabled.

   The `BifRef` index space (`entries`) is assigned from the **full** inventory
   regardless of capabilities, so every BIF's index is identical across VMs with
   different capability sets. This is required, not cosmetic: `BifRef` is
   resolved at lowering time, and a module lowered against one VM's table is
   dispatched against another's (the low-level `dreamvm::Vm` lowers against an
   empty-capability table; the persistent scheduler runs a capability-enabled
   one). Filtering `entries` instead would shift indices and dispatch a lowered
   `BifRef` to the wrong BIF. Because a stale ref can only be formed through
   `by_mfa` (which excludes an unenabled tag), a capability BIF occupying a
   stable index is never reached on a VM that did not enable it.

3. **Per-pillar tags.** Capability tags are per-pillar, not one coarse `test`
   tag: `clock`, `cluster`, `fault`, `doubles`. Least privilege is the safety
   posture's own logic (a clock test must not carry cluster-partition power),
   and a wider enum is nearly free. Only `clock` is wired by this ADR's first
   implementation (pillar 3); the others are the planned tags their pillars'
   veneers will add.

4. **One construction-time capability set.** The enabled set is decided at VM
   construction and threaded into `build_bif_table`. The same set drives the
   per-registry effect gates: enabling `clock` both admits the `dreamvm_test`
   clock BIFs **and** sets `virtual_clock_capable` so the scheduler installs the
   clock. `virtual_clock_capable` folds into this set as the `clock` pillar's
   effect gate. Production `VmConfig` / the default `dreamvm::Vm` construct with
   an empty set and never thread a non-empty one, so no test surface reaches the
   production boot path.

5. **Absence extends to advertisement.** The native-module-export Layer 2
   code-server advertisement (`ensure_loaded` / `is_loaded` / `module_info`,
   [native-module-export.md](../design/native/native-module-export.md)) is populated
   from the same per-VM pass, so an unadmitted module is not advertised and
   `Code.ensure_loaded?/1` answers `false`. Presence and advertisement are one
   decision.

Scope of the tag: this ADR ratifies the axis and wires it for the plain
`BifRegistration` inventory (which the pillar-3 clock verbs use: they are plain
BIFs reaching `vm_registries` through the current-VM thread-local, no `wants_env`
/ `wants_process`). The `EnvBifRegistration` and `ProcessBifRegistration`
inventories gain the identical `capability` field and filter when a veneer verb
first needs an env- or process-shaped tagged BIF; the axis is defined uniformly,
implemented where there is a consumer (simplicity discipline).

## Consequences

- **Absent means absent, structurally.** The posture's negative path is now
  expressible and testable: an empty-capability VM cannot introspect, lower, or
  dispatch a gated BIF, and does not advertise its module. This is the hard
  acceptance bar for the veneer.
- **Production is unchanged and the change is reversible.** Every existing BIF is
  `capability: None`; `BifTable::new()` on a production VM builds the identical
  table it builds today. The axis is additive and default-off. Reverting is
  deleting the tag and the filter branch.
- **Capability lives at construction, never inferred from live state.** This
  matches the trust model's rule (capabilities are explicit at construction) and
  generalizes pillar 3's single `virtual_clock_capable` flag into a set without
  changing that flag's meaning.
- **A registered `#[bif]` no longer guarantees table presence.** This is the
  contract change that makes the ADR necessary rather than a crate-local tweak:
  "the BIF exists in the inventory" and "the BIF is callable in this VM" are now
  distinct, mediated by the capability set. Tooling and docs that equated the two
  must consult the enabled set. In practice only capability-tagged BIFs are
  affected, and only test-capability ones exist today.
- **Foundation-contract awareness.** The change touches `BifRegistration`
  (`dreamvm-error`) and `BifTable` (`dreamvm-bif-erlang`), foundation crates.
  It is additive, default-off, and reversible, so it is not blocked on external
  review, but it is flagged for stewardship awareness as a foundation-surface
  change.
- **What stays out.** No hot-swap of the Rust side, no per-instance modules, no
  hostile-tenant boundary (all per native-module-export). The doubles / cluster
  / fault tags are reserved, not implemented, until their pillars are veneered.
