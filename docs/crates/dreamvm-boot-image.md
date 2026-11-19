# dreamvm-boot-image

Status: implemented envelope, deterministic CLI producer and carrying path,
exact-source code-server admission with raw fallback, and quiet-host
same-binary measurement. Current activation regresses startup and is not an
accelerator; production bundles leave it detached, and extension is rejected
pending cleanup or a separately evidenced redesign of the dormant carriage.

The decision and cleanup boundary are described in
[Boot archives and startup](../design/boot-startup.md) and the
[quiet-host closeout](../perf/runs/boot-image-cold-start-2026-07-22.md).

Layer: 7 (`crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-boot-image` owns the deterministic, versioned envelope for
pre-lowered modules paired with an exact embedded runtime archive. It is the
backend-neutral artifact boundary shared by build-time production and runtime
admission. It does not lower BEAM code, resolve a code path, or install a
module.

This is an internal startup substrate rather than an application-facing SDK.
OTP and Elixir artifacts carry it for deterministic comparison, but production
runtime profiles no longer attach it automatically; ADR 0039 defines the
governing ownership, relocation, admission, and fallback contract.

The CLI build script produces the OTP sibling image only after the embedded ZIP
bytes are finalized. It discovers the exact module set from the archive's
authoritative no-dot boot script, uses the production BIF table for lowering,
and fails instead of omitting any selected module that cannot complete the
parse/lower/encode pipeline. Stock and generated executables carry the image
beside the exact OTP ZIP, while normal `RuntimeBundle` construction leaves it
detached; the minimal profile carries neither artifact. The carried bytes are
dormant pending cleanup or a separately evidenced redesign.

## Contract

The crate provides value-owned types and fallible synchronous operations
for:

- a schema-versioned `BootImage` envelope;
- exact runtime-archive identities and normalized source-entry locators;
- per-module raw BEAM identity, `LoadedModuleInfo`, source type-fact version,
  portable atom-image plan, and opaque relocatable IR payload;
- deterministic canonical encoding and bounded decoding;
- structural and integrity validation with typed errors; and
- applicability results that distinguish an accepted image from a reason to
  use the paired raw source.

The initial envelope is a separate artifact beside the runtime ZIP. Its source
and module tables are canonical and address-free. Counts and lengths are
checked against both the remaining bytes and hard correctness limits before
allocation. The body and each opaque module payload carry SHA-256 integrity
digests. These detect corruption but are not authenticity claims. Decoding owns
the canonical byte buffer, parses bounded metadata, and leaves module payloads
opaque. Lookup uses the canonical module directory and verifies only the
selected per-payload digest; it does not decode unrelated IR payloads.

## Schema version 1

The envelope magic is `DREAMBI\0`. Integers are little-endian, and lengths and
offsets are `u64`. Four length-delimited body sections carry applicability
metadata, the source table, the module directory, and contiguous opaque payload
bytes. The header and metadata make every applicability dimension explicit:

- envelope and relocatable-IR wire schemas;
- lowering-semantics, atom-plan, and symbolic BIF-binding schemas;
- literal/ETF and type-fact projection schemas; and
- the exact supported OTP release.

The closed source-role tags are `OtpRuntime = 1` and `ElixirRuntime = 2`, in
that order. Application sources have no placeholder tag because application
images are deferred; adding one requires a schema decision and bump. Unknown
tags are rejected.

Archive entries use the same canonical rule as runtime ZIP validation:
nonempty relative UTF-8 paths with `/` separators, no leading or trailing slash
or backslash, and no empty, `.` or `..` component. Virtual roots use the
corresponding absolute form with exactly one leading slash. Sources order by
role, root, and exact compressed-archive digest. Modules order by source and
entry path. Payload offsets are contiguous in directory order; gaps, overlap,
and trailing payload bytes are non-canonical format errors.

Structural and integrity failures are `FormatError`. A structurally valid but
stale image returns `ApplicabilityRejection` or `ModuleRejection` for a schema,
OTP, source, or raw BEAM mismatch.
Those values are the code server's typed reason to use the already
selected raw source rather than advance to another code-path entry.

Runtime admission can first use `SourceModuleExpectation` to check the exact
selected archive, entry, and raw BEAM digest without parsing that fallback.
The selected symbolic payload must then prove that its name, MD5, `on_load`
identity, and atom plan agree with the checksum-covered directory metadata
before later CodeServer activation. `dreamvm-code-server` consumes
this path only after ordinary resolution selects the exact paired
embedded runtime archive.

## Ownership boundaries

This crate owns:

- the multi-source, multi-module envelope and its exact schema versions;
- deterministic source and directory ordering;
- normalized locator, duplicate, overlap, bounds, and checksum validation;
- the rule that persistent entries require loader-owned raw BEAM identity; and
- value-only rejection and fallback reasons.

Related owners remain separate:

| Concern | Owner |
| --- | --- |
| BEAM parsing, raw SHA-256, and `LoadedModuleInfo` | `dreamvm-loader` |
| Exhaustive relocatable `DreamModule`/`Instruction` codec | `dreamvm-ir` |
| Atom activation and BIF/NIF rebinding | The CodeServer and destination VM owners |
| Code-path precedence and exact source selection | `dreamvm-code-server` |
| Pending/current/old generations, `on_load`, reload, and purge | `dreamvm-code-server` and `dreamvm-sched` |
| Runtime ZIP production and generated executable assembly | `dreamvm-cli` build and assembly support |
| Native ABI, object manifests, emission, and execution | `dreamvm-native-code` and `dreamvm-jit-cranelift` |

The crate may depend on `dreamvm-ir`, `dreamvm-loader`, and lower-layer
value/codec crates. It must not depend on `dreamvm-code-server`, the scheduler,
the CLI, Cranelift, Tokio, filesystem I/O, or a process-global registry. The
later code-server dependency on this layer-7 crate must remain an acyclic
same-layer edge.

## Binding contract

The artifact stores atom names and BIF MFAs, never their numeric runtime
handles. Its atom plan is the identity-free projection of the complete
portable atom image retained by the finished IR. Runtime admission validates
the symbolic module, complete atom closure, and required destination BIF
resolutions before later CodeServer activation.

A boot image is optional pre-lowered data attached to one exact embedded
archive. It is considered only
after the ordinary code path selects the matching archive entry. Rejection
falls back to that entry's raw BEAM bytes; it never advances to a different
source. Image preparation and destination BIF resolution do not mutate the VM
atom table, so failure may safely retry the exact selected raw BEAM.

The whole BIF inventory and dynamic reduction costs are not image identity.
Required direct calls bind by MFA, external-call caches and NIF interception
are reconstructed, and the live BIF/NIF table remains the cost authority.
Relocatable-IR schema 3 preserves the complete ordered BEAM import table so a
bound image reconstructs export-entry visibility without re-reading `ImpT`.
It also retains schema 2's rule: function-head plain and intercepted
`nif_start` forms as the same marker. Binding derives the destination handle
and arity from the containing MFA, upgrading for current native coverage and
otherwise leaving the marker plain; producer coverage is not preserved.
The current relocatable-IR schema also retains debugger body-marker live X
extents. Its version is part of the envelope applicability metadata, so an
older image is rejected rather than discarding the required debugger roots.

## Out of scope

### Out of domain

- Instruction and metadata wire tags belong beside their types in
  `dreamvm-ir`.
- Runtime source selection, fallback I/O, module generations, and scheduler
  publication belong to the code server and scheduler.
- Runtime archive packing and generated-project copying belong to CLI assembly.
- Native objects and execution contexts belong to the AOT/JIT crates.
- Post-boot VM state, process heaps, mailboxes, timers, ports, and OS resources
  are snapshot concerns, not boot-image contents.

### Deferred

- Compression, memory mapping, zero-copy decode, and custom literal storage
  wait for size, page-fault, RSS, and boot-latency measurements.
- Application images wait for the fixed runtime boot set to establish the
  format and reload behavior.
- Parallel decode/admission waits for a design that preserves deterministic VM
  atom effects and code-load ordering.
- Cross-version format support waits for a post-1.0 compatibility policy.
- Remote caches and signatures wait for an explicit artifact trust model.
- Image-only runtimes are deferred because the first format requires verified
  raw fallback.

## Definition of done

- Every accepted artifact has canonical bytes independent of host paths,
  timestamps, allocation addresses, and unordered collection iteration.
- Malformed, truncated, oversized, duplicate, overlapping, stale, and
  incompatible inputs produce typed errors without panics or partial output.
- Every module is bound to one exact archive entry, raw BEAM SHA-256, OTP MD5,
  and module identity.
- The envelope carries no packed atom/BIF index, pointer, cache, epoch, module
  generation, or native-code value.
- A valid raw runtime remains usable when its optional image is rejected, and
  the rejection is inspectable.
- The crate remains synchronous, sans-I/O, safe Rust, and free of global
  registration.
- Layer checks and the workspace gate pass.

## Performance budget

The artifact was designed to reduce cold-start representation work. Parsing and
lookup must be linear in bounded envelope metadata and the selected module
payload; module demand must not decode unrelated payloads or intern unrelated
atoms. No compression, eager whole-image decode, or checksum policy becomes a
shipping default without measuring boot-to-ready, artifact and executable
size, hashing time, page faults, and RSS against the raw embedded path.

The 2026-07-22 quiet-host comparison found that activation made the primary
process row 3.50% to 3.58% slower, retired 17.13% to 18.78% more instructions,
and raised peak RSS by 10.89% to 11.46%. Although accepted modules skip most
raw parse/lower work, total attachment and admission cost exceeds that saving.
Production therefore leaves the image detached. Do not extend the image set or
make a performance claim from the dormant path.

## Test strategy

- Golden and permutation tests pin canonical bytes and schema sensitivity.
- Negative tests cover every length/count bound, unknown tag or schema,
  truncation, checksum mismatch, duplicate locator, unsafe path, overlap, and
  contradictory module metadata.
- Real pinned-OTP modules prove exact raw identity and `LoadedModuleInfo`
  propagation through an opaque IR payload.
- CLI producer tests derive the exact no-dot set from finalized ZIP bytes,
  prove repeated generation is byte-identical, inspect every persisted identity
  and plan, and fail each selected module's parse/lower/encode pipeline loud.
- Consuming IR tests own exhaustive instruction, literal, metadata, atom-plan,
  and BIF-rebinding round trips.
- Code-server and scheduler tests own raw fallback, path shadowing, atom-cap
  parity, `on_load`, reload/delete/purge, stacktrace, closure, and boot-order
  behavior.
- Integration measurement uses the existing matched disk and embedded
  boot-to-ready lanes. The retained quiet-host record rejects current
  activation; a future redesign requires a new same-binary comparison before
  any public performance claim.

## Runtime stance

Synchronous, deterministic, bounded, and sans-I/O. The crate parses and
constructs value-owned artifact metadata only. It performs no filesystem or
archive reads, atom admission, BIF lookup, code publication, process work,
native invocation, or async scheduling.

## Core-code re-hosted surface (`core_boot_image`)

`dreamvm_boot_image::core_boot_image` provides the zero-legacy-spine boot-image
envelope (`MAGIC = DREAMCBI`) backed directly by `dreamvm-core-code` (Layer 6)
and `dreamvm-core-word` (Layer 4) without depending on `dreamvm-ir` or
`dreamvm-loader`:

- `CoreBootModuleInput::from_beam_bytes` validates and lowers `.beam` payloads
  via `dreamvm_core_code::beam_loader::load_beam_module`, recording the
  module name, OTP MD5, `on_load` presence, `Insn` count, export count, and
  `compute_code_module_sha256` fingerprint.
- `encode_core_boot_image`, `decode_core_boot_image`, and `CoreBootImage::build`
  enforce explicit `MAX_CORE_BOOT_*` caps before allocation, verify whole-body
  and per-payload SHA-256 digests before materialization, and reject duplicate
  module names, stem mismatches, truncated, trailing, overlapping, or
  non-canonical inputs.
- `verify_core_boot_applicability` and `CoreBootImage::select_source_module`
  check target endianness, host pointer width, numeric schema dimensions, the
  SHA-256 toolchain/schema identity (`compute_core_toolchain_sha256`), the OTP
  release string, source archive digest, and raw `.beam` digest.
- `CoreSelectedModule::materialize_code_module` loads and verifies a
  `CodeModule` directly against directory metadata.
- `core_boot_header_probe` exports a register-returned 56-byte header probe with
  zero `sret` spills and zero bounds panics.
