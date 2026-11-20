# 0037: The `dream_extensions` capability (default-off, OTP-faithful default VM)

Status: Accepted; implementation partly retired. The default-off invariant and
the argument-level effect gate still hold: `VmSettings::dream_extensions`
defaults off and crypto's `aes_ofb` alias takes the OTP rejection path unless
it is set. The construction-time enable (`Vm::enable_dream_extensions`) and
the whole-BIF `capability = "dream_extensions"` shape rode ADR 0036's BifTable
axis and were deleted with the former scheduler, so no current VM can enable
the capability. Reviving the enable path needs a construction-time setting in
the current runtime; whole-BIF extensions also need ADR 0036's axis.
Date: 2026-07-18

> **Note on the first consumer (`aes_ofb`).** `aes_ofb` is a *provisional,
> demonstrative* first consumer: kept, gated behind `dream_extensions`, to
> exercise the capability end-to-end, not a committed long-term extension. It is
> a narrow convenience length-alias the pinned OTP declines (OTP provides only
> the keyed `aes_{128,192,256}_ofb`), and its long-term retention is **TBD**: it
> may later be removed to match OTP outright rather than kept behind the
> capability. What is settled here is the mechanism and the OTP-faithful-default
> invariant; `aes_ofb`'s standing as the exemplar is not, and a future session
> should not read it as a settled keep.

Relates to: ADR 0036 (the BifTable capability axis: this extends it),
ADR 0008 (differential testing against C BEAM), the BEAM-compatibility
stewardship axis (`docs/stewardship/beam-compatibility.md`), and the trust
model's "capabilities are explicit at construction" rule.

## Context

BEAM-compatibility is non-negotiable: a `.beam` input DREAM loads must behave
as C BEAM behaves on the same input, on a default VM. The usual failure this
guards against is DREAM doing *less* than OTP. But DREAM also sometimes does
*more*: it offers a BEAM-visible surface the pinned OTP rejects. Left
unguarded, that is the same adoption footgun in reverse: code written against
DREAM "works" on DREAM and `badarg`s on production OTP.

The concrete case that forced this ADR: `dreamvm-bif-crypto` advertised and
accepted the generic length-alias cipher `aes_ofb` in
`crypto:supports(ciphers)` and `crypto:crypto_one_time/{4,5}`. The
`mise.toml`-pinned OTP 29.0.1 build has **no** such alias: it exposes only the
keyed forms `aes_128_ofb` / `aes_192_ofb` / `aes_256_ofb` and rejects the
generic `aes_ofb` at `get_init_args`' provider lookup with
`error:{badarg,{"api_ng.c",244},"Unknown cipher"}`, and omits it from
`supports(ciphers)` (verified live against the pinned build). So
`crypto:crypto_one_time(aes_ofb, ...)` succeeds on DREAM and `badarg`s on OTP:
a silent, security-adjacent divergence exactly of the kind BEAM-compat exists to
prevent.

This is not a one-off. As DREAM grows a Rust-facing story, more BEAM-visible
extras that exceed or diverge from the pinned OTP are likely. The project needs
a *general, enforceable* rule: the default VM is OTP-faithful for pure-BEAM
code, and any BEAM-exposed surface that diverges-from-or-exceeds OTP is off
unless explicitly opted in.

ADR 0036 already built the substrate. It added a capability axis to the BIF
table: a `#[bif]` may carry `capability = "<tag>"`, `BifTable::with_capabilities`
admits only registrations whose tag is enabled, `BifRef` indices come from the
*full* inventory so they are stable across capability sets, and one
construction-time capability set both admits tagged BIFs and drives per-tag
effect gates (the `clock` tag admits the `dreamvm_test` clock verbs **and** sets
`virtual_clock_capable` so the scheduler installs the virtual clock). ADR 0036's
tags are all *test-veneer* tags (`clock`, `cluster`, `fault`, `doubles`) whose
posture is "absent means absent": a production RPC must not be able to freeze
a cluster.

A DREAM-extensions capability is a **second consumer of that same axis**, with a
different posture: not "absent for safety" but "off for OTP-fidelity". It is for
BEAM-exposed extras *outside of tests*, distinct from the `dreamvm_test`
veneer, whose job is test-only surface.

## Decision

Add a single default-off construction-time capability, tag **`dream_extensions`**,
that gates every BEAM-visible DREAM surface which diverges from or exceeds the
pinned OTP. It rides ADR 0036's axis; it is not a parallel mechanism.

1. **What qualifies as an extension.** A surface is an *extension* (and must be
   gated) iff, on the pinned OTP, a pure-BEAM program can observe DREAM
   behaving differently: a BIF OTP does not export, an accepted argument OTP
   rejects, an advertised capability atom OTP omits, or a return where OTP
   raises. Behaviour that already matches OTP is **not** an extension and stays
   unconditional (e.g. the keyed `aes_128_ofb` family, which OTP fully
   supports, is untouched). Test-only surface is **not** an extension: that is
   the `dreamvm_test` veneer's job (ADR 0036); `dream_extensions` is strictly
   for extras exposed to the BEAM outside of tests.

2. **Default-off invariant.** A default `dreamvm::Vm`, `VmConfig`, and the
   production daemon construct with `dream_extensions` **disabled**. In that
   state the VM's observable behaviour on pure-BEAM input matches the pinned
   OTP; every extension is rejected exactly as OTP rejects it, differential-
   proven (ADR 0008). Enabling the capability is an explicit construction-time
   act (`Vm::enable_dream_extensions` and the equivalent seed/scheduler entry),
   never inferred from live VM state.

3. **One flag, not a namespace (for now).** `dream_extensions` is a single
   boolean tag, not a per-feature namespace. Least-privilege drove ADR 0036's
   per-pillar *test* tags because those powers differ in blast radius (a clock
   test must not carry cluster-partition power). Extensions do not carry that
   asymmetry (they are compatibility opt-ins, not privileges), so one flag is
   the honest shape and a namespace would be a half-baked abstraction with one
   member. If a future extension needs to be opted into independently (e.g. a
   heavy or irreversible one), it gets its own tag then, on this same axis;
   nothing here forecloses that.

4. **How a surface opts in.** Two shapes, matching the two ways an extension can
   appear:
   - **Whole-BIF extension** (a `dreamvm`-exposed function OTP lacks): tag it
     `#[bif(capability = "dream_extensions")]`. ADR 0036's filter then keeps it
     out of a default VM's `by_mfa` (structurally absent to introspection,
     lowering, and dispatch) and present only when the capability is enabled.
   - **Argument-level or advertisement extension** (an extra argument value or
     advertised atom on an *always-present* BIF, like `aes_ofb`): the BIF body
     consults the VM's runtime extensions flag and, when off, takes the exact
     OTP rejection path. The flag is read through
     `dreamvm_resources::vm_settings::VmSettings::dream_extensions_enabled`, the
     lower-crate per-VM settings slot the scheduler installs each slot and that
     format/crypto BIFs already read for other per-VM settings. This is the
     `dream_extensions` tag's **effect gate**, the exact analogue of `clock`
     installing the virtual clock: enabling the tag both admits any
     `capability = "dream_extensions"` BIFs **and** sets
     `VmSettings::dream_extensions`.

5. **Relationship to ADR 0036 and index stability.** `dream_extensions` is one
   more tag in the one construction-time capability set ADR 0036 defines. It is
   threaded into `BifTable::with_capabilities` alongside the test tags. The
   index-stability invariant is preserved for free: `with_capabilities` assigns
   `BifRef` indices from the full inventory regardless of the enabled set and
   filters only `by_mfa`, so adding the `dream_extensions` tag to the enabled
   list shifts no index, and while no `capability = "dream_extensions"` BIF
   exists yet, adding one later occupies a stable reserved index reachable only
   on a VM that enabled the tag (ADR 0036's argument, unchanged). The
   construction surface keeps the two postures legible: test tags flow through
   `enable_test_capability` (the "absent means absent" security posture), the
   extensions flag through `enable_dream_extensions` (the "OTP-faithful default"
   compat posture); both feed the one set that builds the table.

6. **First proving consumer: `aes_ofb`.** The generic `aes_ofb` alias is moved
   behind `dream_extensions`. On a default VM `crypto:supports(ciphers)` omits
   `aes_ofb` and `crypto:crypto_one_time(aes_ofb, ...)` /
   `crypto:crypto_init(aes_ofb, ...)` reject at the provider-lookup stage with
   `{badarg,{"api_ng.c",244},"Unknown cipher"}`, byte-identical to OTP 29.0.1.
   With the capability enabled, `aes_ofb` is advertised and resolves by key
   length (the pre-existing DREAM convenience). The keyed `aes_{128,192,256}_ofb`
   forms are OTP-supported and stay unconditional.

Scope of this ADR: it ratifies the `dream_extensions` capability and wires its
effect gate (the `VmSettings` flag + the `aes_ofb` consumer). The whole-BIF
`capability = "dream_extensions"` shape is defined and reachable through the
existing `with_capabilities` plumbing, but, following ADR 0036's own
"implemented where there is a consumer" discipline, no such BIF is added until
one exists.

## Consequences

- **The default VM is OTP-faithful, enforceably.** A divergence-or-excess is now
  a gate-able defect: either it is unconditional and matches OTP, or it sits
  behind `dream_extensions` and a differential proves the default path rejects
  it as OTP does. The `aes_ofb` silent divergence is closed and locked by a
  differential.
- **Extensions are discoverable and opt-in, not surprises.** A BEAM program that
  wants DREAM's extras asks for them at VM construction; a program that does not
  gets OTP semantics unchanged. This mirrors the additive-extension rule the
  BEAM-compat axis already commits to (typed mailboxes, native processes): pure-
  BEAM code observes BEAM semantics.
- **Production is unchanged and the change is reversible.** No production
  constructor enables `dream_extensions`; the default table and default VM
  settings are byte-identical to before. Reverting is deleting the flag and the
  consumer's gate branch.
- **A registered convenience no longer implies availability.** As ADR 0036 made
  "in the inventory" distinct from "callable in this VM", this makes "DREAM
  implements it" distinct from "a default VM exposes it". Only extension-tagged
  surface is affected, and only `aes_ofb` exists today.
- **What stays out.** No per-feature extension namespace until a feature needs
  independent opt-in; no test surface (that is `dreamvm_test`); no hostile-tenant
  boundary (the capability is a compatibility control, not a security sandbox).
