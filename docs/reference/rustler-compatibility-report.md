# Rustler compatibility report

Use the compatibility report to see which Rustler-shaped native code was
actually linked into one DREAM executable:

```console
$ ./my-app inspect rustler-compatibility
$ ./my-app inspect rustler-compatibility --json > rustler-compatibility.json
```

Run the command on the assembled application, not the stock `dreamvm` binary.
The stock binary contains no application native crates, so an empty `crates`
array is expected there.

The human form answers the quick questions: which crates and BEAM modules use
the shim, which NIFs and resources they contributed, and what important limits
apply. The versioned JSON form is useful in build checks and deployment
records.

This is a read-only inventory. It does not load a module, call a NIF, scan
dependency source, or prove that an arbitrary crate uses only supported
Rustler APIs.

## Reading a report

A Rustler crate crosses three build-time layers:

1. The native crate's `Cargo.toml` depends on `rustler`. `dreamvm build`
   auto-detects that dependency, patches it to DREAM's source shim, and stamps
   `rustler_shim: true` into `BuildInfo` (`NativeCrate`). (`dreamvm.toml` has
   no `rustler_shim` field and rejects unknown keys.)
2. `rustler::init!` contributes the BEAM module and optional load callback.
3. Each `#[rustler::nif]` and automatically registered resource contributes
   link-time metadata.

The report correlates those existing records. A crate row shows the stamped
`BuildInfo` (`NativeCrate`) record and whether Rustler-generated metadata is
linked. Each module then lists:

- its optional load callback;
- its NIF MFAs (module, function, and arity), scheduling class, and cost
  declaration state; and
- its automatically registered resource names, Rust types, ordinary `Drop`,
  custom destructor, and process-down callback flags.

Manual `Env::register::<T>()` calls run inside a load callback. They are not
automatic declarations, so the report names that as a coverage gap instead of
pretending to discover it statically.

## Cost rows

Rustler-compatible NIFs carry a fixed reduction value of one so they fit
DREAM's dispatch table. The report preserves that exact executable metadata,
including `evaluated_shape`, `evaluated_constant`, `schedule`, and
`disposition`.

`rustler-report-only` is the important status. The value is a fixed cold
compatibility baseline (`1`), not a benchmark, an author-chosen cost, or
evidence that every NIF performs equal work. Live scheduler dispatch uses
automatic adaptive reduction billing (with deterministic `1 + extra_reds`
accounting in simulation), and static `cost = ...` attributes are rejected on
DREAM-native functions. Use DREAM-native `#[bif]` functions with
`ctx.charge_bytes`, `ctx.charge_items`, or `ctx.charge_work` when explicit
scheduler accounting is needed.

## Compatibility summary

The report includes a small, stable summary so a saved artifact remains useful
without a matching documentation checkout. The detailed item-by-item authority
is the [Rustler shim compatibility ledger](rustler-shim-ledger.md) named by
`ledger_authority`; the embedded summary is intentionally coarse and is not a
terminal conformance certificate.

Supported profile-family IDs:

- `same-source-assembly`
- `safe-codecs-and-derives`
- `scheduler-aware-dispatch`
- `module-load-and-resources`
- `bounded-env-capabilities`
- `vm-local-etf-and-resource-recovery`

Caveat IDs:

- `profile-not-complete-rustler`
- `map-order-unspecified`
- `cost-is-report-only`

Permanent-decline IDs:

- `raw-c-nif-abi`
- `handleless-owned-env`
- `arbitrary-thread-send`
- `retrofitted-dirty-cancellation`
- `unsafe-and-raw-helpers`

Each emitted item includes a plain-language summary and migration guidance.
For example, `handleless-owned-env` points new code toward explicit VM or
process handles because DREAM can host more than one VM in a process and
cannot safely guess which VM an ambient environment means.

`vm-local-etf-and-resource-recovery` means the exact VM can validate its own
`LOCAL_EXT` values and weakly recover a still-live Rustler resource allocation
from an encoded or textual reference. The bytes or reference text are not
resource owners: after the final allocation owner is released, the same
identity decodes as an ordinary reference. A foreign VM cannot recover it.

## JSON schema version 1

The top-level shape is:

```text
schema_version
profile
executable { path, sha256, size_bytes }
build | null { runtime_profile, rust_target, manifest_sha256, lockfile_sha256 }
crates[]
ledger_authority
ledger_scope
supported[]
caveats[]
permanent_declines[]
coverage_gaps[]
```

`build` is present for a `dreamvm build` output. The manifest and lockfile
hashes bind the report to the assembly inputs; the executable hash binds it to
the binary that produced the report. A crate's `manifest` object carries its
source path and the `rustler_shim` boolean stamped into `BuildInfo`
(`NativeCrate`) when `dreamvm build` auto-detected a `rustler` Cargo
dependency. Linked-only custom binaries without generated build information can
still report NIF and resource inventory, but cannot correlate build provenance.

Crates, modules, NIFs, resources, and coverage gaps have deterministic
lexicographic ordering. Linker inventory order and function-pointer addresses
are not reported.

## What coverage gaps mean

Coverage gaps keep the report accurate:

- `static-inventory-only` means linked declarations are not a runtime test.
- `manual-resource-registration` means a load callback may register more
  resource types at runtime.
- `undefined-map-order` means Rustler does not promise that `MapIterator`
  visits pairs in the same order on ERTS and DREAM.
- `build-provenance-unavailable` means the running binary did not stamp
  generated build information.
- manifest/inventory mismatch rows mean a crate was marked for the shim but
  contributed no visible surface, or contributed Rustler surface without a
  matching marked build entry.
- `module-surface-without-init` means linked NIF or resource metadata has no
  matching `init!` module interception.
- `unexpected-rustler-cost-metadata` means a linked Rustler NIF no longer has
  the fixed-one, report-only compatibility metadata expected by this profile.

These are diagnostic facts, not automatic build failures. Decide whether a
mismatch is intentional for the executable being inspected.

## Related reading

- [Rustler shim compatibility ledger](rustler-shim-ledger.md) is the
  item-by-item Rustler 0.37.4 surface coverage and permanent-boundary authority.
- [Migrating NIFs](../guides/polyglot/07-migrating-rustler-nifs.md) explains the safety, runtime,
  and migration tradeoffs between Rustler and DREAM-native functions.
- [Native functions](rust-sdk/native-functions.md) shows both authoring paths.
- [Assembling an application](rust-sdk/assembly.md) documents native crate
  assembly and automatic Rustler source-shim patching.
