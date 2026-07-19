# Rustler compatibility

## Outcome

An existing high-level Rustler 0.37 NIF crate can use DREAM's `rustler`-named
source shim through the documented assembly workflow, with the same Rust source
tested against stock Rustler and DREAM. Every upstream surface is ultimately
classified as supported with evidence or permanently declined with a clear
compile-time diagnostic and migration path.

The authoritative item-by-item ledger and dependency notes live in the
[Rustler shim roadmap](../rust-interop/18-rustler-shim-roadmap.md). The
[crate scope](../crates/dreamvm-rustler-shim.md) owns the current API contract,
and ADR 0025 owns the Rust-native boundary. This plan only fixes the program
order and completion bar.

## Work sequence

1. Complete leaf codecs, traits, module paths, derives, feature spellings, and
   safe call-scoped helpers through the existing `Term<'call>` arena. Every
   claim extends the same-source ported-NIF oracle.
2. Add generation-aware module-keyed `load_nif` transactions before resources.
   Initial load, repeated load, replacement, rollback, purge, and callback
   ordering must be explicit; unsupported options may never be ignored.
3. Add a per-VM transactional resource-type registry attached to pending,
   current, and old module generations. Registration inventory is filtered to
   the linked consumer's owner and module.
4. Implement `ResourceArc` on an immutable shared resource allocation with
   exact VM and generation leases. Do not adapt DREAM's close/tombstone
   `Resource<T>` into Rustler identity semantics merely because it has a
   similar name.
5. Layer ordinary resource codecs and the common `#[resource_impl]` profile on
   that substrate. Add callbacks and compatibility sugar only after
   registration rollback and exactly-once destruction are proven.
6. Add independent resource monitors; add resource-backed binary aliasing last,
   after its storage lifetime is proven.
7. Finish realistic ports and expand the three-leg ETF oracle and assembly
   report until the ledger has no partial or design-gated row.

## Permanent boundaries

Completion does not mean reproducing Rustler's C/ERTS implementation model.
The following remain permanently declined:

- the general C `erl_nif` ABI, `NIF_TERM`/`NIF_ENV`, `ErlNif*`, `enif_*`, the
  public `sys`, `wrapper`, and C-facing `codegen_runtime` machinery, dynamic
  `.so` loading, and dynamic C resource calls;
- the ERTS allocator surface and constructing raw NIF entries directly;
- exact handleless `OwnedEnv`, process-independent environments, `SavedTerm`
  coupled to that model, arbitrary-thread handleless `enif_send`, and the
  Rustler worker APIs built on it; use explicit VM/process handles and detached
  terms instead;
- retrofitting DREAM cancellation points into an unmodified dirty Rustler NIF
  body; compatibility bodies retain Rustler's run-to-completion behavior; and
- a general-purpose C compatibility shim. A future curated C shim requires a
  concrete consumer and a new ADR exception.

Raw or unchecked constructors that would bypass DREAM's safe call arena or the
unsafe-code policy remain declined even when the corresponding safe high-level
behavior is supported.

## Completion gates

- The roadmap ledger contains only supported rows, documented representation
  caveats where upstream leaves behavior unspecified, and permanent declines.
- Every supported semantic row has a stock-Rustler/DREAM same-source oracle or
  another explicitly justified differential proof.
- Load and resource tests cover two independent VMs, generation transitions,
  callback order and rollback, duplicate and `register = false` behavior,
  resource-only modules, stale and cross-VM handles, and exactly-once drop.
- Assembly proves a nontrivial unchanged Rustler dependency graph, not only a
  hand-written shim smoke test.
- The public native-extension and assembly guides describe the supported path,
  caveats, and migration diagnostics for both Rust-first and BEAM-first users.
- The workspace gate and the dedicated ported-NIF check pass.
