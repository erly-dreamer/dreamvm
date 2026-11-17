# Native cost declaration census

Use the native cost census to answer which native cost declarations were
actually linked into an executable:

```console
$ dreamvm inspect native-costs
$ dreamvm inspect native-costs --json > native-costs.json
```

Run it on the assembled application executable. Link-time inventories are
executable-specific, so that binary includes the DREAM-native and
Rustler-compatible crates named by its build manifest. When available, the
report carries generated `BuildInfo` beside the resolved executable path,
SHA-256, and size. Each native build entry includes the manifest's exact
`rustler_shim` boolean as well as its name and source.

An abbreviated JSON row looks like this:

```json
{
  "pole": "env",
  "module": "native_extension",
  "function": "add",
  "arity": 2,
  "native_impl": "native-extension-native",
  "declared_cost_kind": "literal",
  "evaluated_constant": 5,
  "disposition": "source-explicit-authoritative"
}
```

This row comes from the repository's checked `examples/native-extension`
application; the full emitted row also carries the fields documented below.

`module`, `function`, and `arity` form the BEAM MFA: the address BEAM code uses
to call a function. A registration is the Rust declaration linked to that MFA.
Its *pole* says which calling context it needs: `stateless` for an ordinary or
dirty function, `process` for direct process-table access, or `env` for a
call-scoped environment. `native_impl` is the Cargo package that contributed
the registration. A reduction cost is a charge against a BEAM process's
cooperative scheduler budget; it is not elapsed time. Binding a BIF's literal
arguments adds no separate reduction charge. The call instruction, native body,
and any garbage collection retain their own charges.

## What the status means

This is an advisory declaration census. It does not benchmark native code,
invoke a BIF body, calibrate costs, generate a cost table, install an overlay,
or change dispatch and reduction accounting. Running it changes nothing.

Every stateless, process-aware, and environment-aware registration appears as
a row. Rows record MFA, inventory pole, Cargo package, Rust module path,
authoring surface, source cost shape and spelling, evaluated constant or
dynamic-callback shape, schedule, charge owner, cost origin, and capability
where supported. Hand-written registrations without complete evidence remain
visible as `legacy-incomplete`.

The dispositions are deliberately conservative:

- `source-explicit-authoritative`: a DREAM declaration pins the cost;
- `eligible-default-advisory`: the macro supplied its fallback, with no active
  override implied;
- `rustler-report-only`: DREAM's forced baseline of one is a compatibility
  rule, not evidence that the Rustler author selected a cost;
- `dirty-report-only`: dirty work is not scheduler-thread work;
- `body-continuation-intercept-report-only`: work is charged outside the
  descriptor; and
- `legacy-incomplete`: a manual row lacks complete source metadata.

These are scheduler-policy dispositions, not measurement permissions. The
offline advisory harness may observe a reviewed, capability-free, normal
stateless constant whose descriptor owns charging, including a
`source-explicit-authoritative` row. Its evidence preserves that policy
disposition separately from the advisory observation disposition and never
recommends or installs a replacement cost.

`coverage_gaps` names cost-owning mechanisms outside the three inventories.
The actual handlers and live charges in the ordered interpreter
runtime-intercept chain are outside this report, even when a fallback or shadow
registration makes the MFA visible as declaration evidence. Interpreter-owned
opcode implementations and non-registration helpers also need their own
declaration design. Registered continuation-owned rows remain visible with a
report-only disposition; the census does not confuse them with those gaps.

## JSON stability and hashes

Schema version 1 has this top-level shape:

```text
schema_version
executable { path, sha256, size_bytes }
build | null
semantic_hash_basis
semantic_inventory_sha256
entries[]
coverage_gaps[]
```

Entries sort by module, function, arity, pole, package, and module path. Linker
order and function-pointer addresses are never hash inputs. `identity` is the
compact JSON tuple `[pole,module,function,arity,native_impl,origin]`, so unusual
BEAM atom text remains escaped and cannot collide with field separators.
`dreamvm.native-costs.entry-semantics.v1` means compact JSON with object keys
sorted lexically. To recompute an entry fingerprint, copy the emitted entry,
remove `fingerprint_basis` and `fingerprint_sha256`, serialize the remaining
object in that form, and hash those bytes with SHA-256. To recompute the
inventory fingerprint, put those same canonical objects in emitted entry order,
serialize the compact JSON array, and hash it. The executable hash identifies
the inspected subject only. It is not a semantic inventory or future overlay
identity.

Duplicate identities and duplicate MFAs within one pole fail rather than emit
an ambiguous report. The same MFA may deliberately exist in different poles
because context-aware dispatch and a stateless fallback are distinct rows.

## Current limit

The census preserves declaration evidence; it does not establish whether a
cost is accurate. Measurement, calibration methodology, review policy, and any
future opt-in overlay are separate work. An overlay must consume a reviewed
semantic inventory rather than keying behavior to an executable hash, and must
not silently override authoritative or report-only rows. Observing an explicit
row does not make it eligible for an overlay.
