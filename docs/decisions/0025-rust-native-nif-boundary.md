# ADR 0025: Rust-native NIF boundary as the spine; no general C `erl_nif` ABI

Status: accepted (2026-07-03)

Amended 2026-07-18: decision point 6's general rejection of a Rustler API
shim was revisited on adoption evidence. DREAM now ships a high-level,
source-compatible Rustler 0.37 shim and intends to complete that surface up to
the permanent semantic boundaries recorded in the
[shim scope](../crates/dreamvm-rustler-shim.md) and
[completion roadmap](../plans/rustler-shim-ledger.md). This does
not authorize process-independent `OwnedEnv::new()`, arbitrary-thread
handleless `enif_send`, or worker APIs coupled to those semantics: DREAM
supports multiple explicit VMs per OS process, so their migration remains
`Node`/`ProcessHandle` plus detached `OffHeapTerm` storage. Exact `SavedTerm`
APIs coupled to an owned environment are declined; detached terms themselves
are not. Point 1 already makes resources part of the Rust-native spine, so
Rustler resources are required high-level shim work rather than a C-ABI
exception. Points 2 and 3 are unchanged: the general C ABI, raw `sys`, dynamic
`.so` loading, and C dynamic-resource calls remain permanently out of scope,
while a curated allowlisted C shim remains unauthorized unless an
un-re-authorable concrete consumer triggers a separate future ADR.

The NIF-0 decision gating the v0.7 NIF track
(`docs/perf/experiments/nif-abi.md`). Builds on ADR 0003 (the `#[bif]` macro
surface), ADR 0008 (differential oracle), ADR 0013 (narrow `Term`), ADR 0014
(trap/resume as the async substrate), and ADR 0021 (necessary-FFI carve-out).
Constrained by the roadmap's one-boundary rule: v0.7's NIF native-call ABI and
v0.8's Erlang<->Rust interop are ONE native-call + native-process boundary,
built once, with v0.8 as the known consumer (`docs/design/roadmap.md`).

## Context

DREAM has no NIF runtime. `erlang:load_nif/2` is intercepted
(`dreamvm-interp/src/dispatch/runtime_code_loading.rs`, the `("load_nif", 2)`
arm): the default reply is a BEAM-faithful `{error,{load,not_supported}}`;
three `.so` basenames (`crypto`, `bcrypt_nif`, `argon2_nif`) fake-`ok` and
`prim_tty` gets a distinct `{error,{reload,prim_tty}}` its `load/0` second arm
accepts, so those wrapper modules' `-on_load` hooks commit and DREAM's
native Rust BIF kernels answer at MFA dispatch instead of any C NIF loading.
The remaining honest-`notsup` surfaces that exist only as NIFs upstream:
zstd (OTP 28+), exotic-curve/PQC crypto, esock/`prim_socket` (consumer-gated;
degrades exactly like an esock-disabled OTP build), plus arbitrary user NIFs.

`ERL_NIF_TERM` is a C BEAM `Eterm` machine word; parts of the `enif_*` API
(`enif_is_identical`, `enif_compare`) bit-inspect the word with no env. DREAM's
narrow tagged-u64 `Term` (ADR 0013) shares none of that layout: different
tags, i61 vs i60 smallints, Rust-heap pointers rather than process-heap
offsets, atom/pid/port/ref boxed rather than immediate. Any binary-compatible
`erl_nif` therefore requires a per-call Eterm-emulation arena plus a
marshaling shim at every `enif_*` boundary: large, unsafe, and coupled to
ADR 0013 internals precisely while the v0.7 perf program wants freedom to
move them (the immediate-atoms/pids follow-on would move the shim's target).

Those layout examples describe the original owning `Term`. The selected
execution word now admits OTP's i60 Small range within its 61-bit physical
payload, as amended in ADR 0013. This does not change the C-ABI decision.

The options:

- **(A) Full binary-compatible `erl_nif`**: existing `.so` files load
  unmodified.
- **(B) DREAM-native Rust NIF interface**: rustler-shaped, speaks DREAM
  `Term` natively; no `.so` ABI. Loads zero existing binary NIFs; the named
  surfaces are re-authored in Rust.
- **(C) (B) as the spine plus a narrow curated `erl_nif` shim** for a vetted
  `.so` set.

## Decision

1. **(B) is the spine.** The native boundary is Rust-native: one call
   context (`Env`), one outcome protocol (return / exception / trap /
   await-reserved), typed argument conversion, `Resource<T>` for opaque
   state, native processes for stateful services. All native surfaces
   (first-party BIF crates, re-authored NIF replacements, and the v0.8
   interop layer) target it.
2. **General C `erl_nif` binary compatibility is permanently out of scope**
   (confirming the existing known-limitations posture). "NIF support" in
   DREAM means: the Erlang-visible contract of a NIF-backed package
   (module/function/arity/semantics) is satisfied by compiled-in Rust,
   differentially verified against OTP per ADR 0008. The `.so` never loads
   by default.
3. **(C)'s curated shim is deferred behind a trigger, as its own future
   ADR.** Trigger: a concrete consumer whose NIF demonstrably cannot be
   re-authored in Rust at acceptable cost. Until then no Eterm arena, no
   `dlopen` path, no shim crate. If built, it rides the same boundary (a
   shim call is one more native fn) under the ADR 0021 necessary-FFI
   carve-out, curated allowlist only.
4. **NIF-package interception is promoted from hand-wired special cases to
   registry data**: package name, `.so` basenames to fake-`ok`, MFA->kernel
   routing table, verified-against package-version range. Collisions are a
   boot-time error.
5. **Dispatch precedence is baked at table-construction time, never checked
   per call.** Native-BIF-wins for registered MFAs and interception routing
   are resolved when dispatch tables are built (boot / module load); any
   collision is a boot- or load-time error. No dispatch site consults a
   precedence rule at call time. (OTP precedent: NIF eligibility is a
   compile-time per-module property; cross-module override is structurally
   impossible. DREAM's v0.5 BIF-shadowing bug was a per-call precedence
   failure; this decision makes that bug class unrepresentable.)
6. **rustler compatibility is a migration guide, not an API shim.** rustler's
   API assumes C-BEAM env semantics (process-independent environments,
   `enif_send` from arbitrary threads) that this boundary deliberately does
   not reproduce; a shim would be a permanently-maintained second API
   competing with the first. Revisit only on adoption evidence.

## Why (B) over (A)/(C)-now

- Every shipped mechanism is already (B)-shaped: the `#[bif]` macro,
  `Resource<T>` + GC drop hook, `RustProcess`, the async-BIF park/resume
  bridges (`BifReturn::Trap` + `pending_trap`), MFA interception. (A) bolts
  a foreign-shaped boundary next to a native one.
- The gap surfaces that matter (zstd, curves, eventually esock) are
  re-authorable with well-vetted Rust crates: the same curated motion that
  already delivered crypto, ssl, asn1, jiffy, password, inet.
- Safety: the payload-validation soundness argument of ADR 0021 does not
  extend to arbitrary native code; any `.so` path reintroduces VM-corruption
  risk for the whole process space. (B) keeps the default surface
  memory-safe.
- Term-representation freedom: (A) couples the NIF surface to ADR 0013
  internals during active perf work on exactly those internals.
- v0.8 can only be ergonomic over a native boundary; nobody builds
  ergonomics over an Eterm-emulation arena.

## Consequences

- zstd/curve/esock support = re-authoring work (sized in the NIF experiment
  doc as NIF-5 and successors), not loader work. Differential oracles per
  surface (ADR 0008).
- Third-party native code is compiled in (Cargo), not loaded at runtime.
  Pre-1.0 there is no dynamic plugin ABI; the distribution story for
  operator-assembled binaries is a design item that lands before any
  third-party consumer ships (not before the first-party zstd surface).
- The boundary work (NIF-1..NIF-4) proceeds without any Eterm-compat
  constraint; the curated loader (NIF-6) stays unscheduled until the (C)
  trigger fires.
- If a major adopter arrives with an un-re-authorable `.so`, the cost of
  that day is the (C) shim ADR: a known, bounded escape hatch, not a
  redesign.
- The `dreamvm-bif-pg` struct-dispatch exemption (ADR 0003 amendments)
  remains a single grandfathered exemption: the boundary's native-process +
  trap design absorbs the stateful-native-surface pattern going forward.

## Rejected alternatives

- **(A) as the default**: an Eterm-emulation arena + ~90 load-bearing
  `enif_*` shims + a permanent fidelity treadmill + unsafe surface + ADR
  0013 coupling, to serve a long tail the curated strategy has so far never
  needed. Rejected permanently as a *general* capability (not merely
  deferred).
- **(C) now**: pre-authoring the shim without a consumer is speculative
  unsafe code; seams land with their forcing consumer.
- **rustler API shim**: leaky second API; port guide instead.
