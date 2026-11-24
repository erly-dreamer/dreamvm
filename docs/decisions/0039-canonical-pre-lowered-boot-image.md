# 0039: Canonical pre-lowered boot images

Status: Retired (2026-11-21)
Date: 2026-07-18

Retired: the measured image activation regressed startup, the `CoreVm`
cutover removed the image producer, and the envelope crate
(`dreamvm-boot-image`), `RuntimeBundle` attachment, code-path origin and
diagnostic activation switch are deleted. Every runtime loads raw BEAM bytes.
The decision below is kept as history; a revival needs a fresh ADR.

Relates to: ADR 0005 (scope before dependents), ADR 0008 (BEAM
compatibility), ADR 0010 (runtime code path), ADR 0034 (scheduler-owned code
load transactions), and ADR 0038 (AOT source identity and artifacts).

## Context

Booting an embedded runtime repeatedly parses ZIP metadata, reads and inflates
BEAM entries, validates their containers, disassembles their instructions,
interns atoms, and lowers the result into `DreamModule`. Existing profiles show
that this representation work costs more than executing the boot instructions
themselves. A pre-lowered boot image can remove part of that work, but only if
it preserves the ordinary loader's source selection, validation, atom
admission, native binding, reflection, hot-code, and failure behavior.

Serializing `DreamModule` with a general Rust object serializer is not a stable
boundary. The type contains VM-local atom and BIF indexes, runtime-derived
caches, process-local synthetic identities, and implementation-specific Rust
layouts. Some of those values are deliberately rebuilt for every VM. An image
also cannot become a higher-precedence code source: a user path, `.ez` archive,
escript, filesystem replacement, or explicit `load_binary` must keep the same
meaning it has without the accelerator.

The exact raw BEAM digest introduced for AOT is the required source identity,
but a boot image is not a native-code artifact. It must remain useful when AOT
is disabled or unavailable, and AOT must remain useful without a boot image.

## Decision

### Ownership and layers

A new `dreamvm-boot-image` crate at layer 7 will own the versioned,
deterministic, multi-module artifact envelope. It will be synchronous and
sans-I/O. It may depend on `dreamvm-ir` and lower-layer identity and term
crates, but not on the code server, scheduler, CLI, Cranelift, or an async
runtime. Its scope document precedes the crate itself, as required by ADR 0005.

`dreamvm-ir` owns the exhaustive relocatable encoding of one `DreamModule`.
The codec lives beside `Instruction` and its secondary operand and metadata
types, so adding an instruction cannot silently omit its wire representation.
It rebuilds private derived data without exposing the in-memory layout.

`dreamvm-code-server` will own pairing an image with the exact embedded source,
checking applicability after ordinary code-path resolution, falling back to
raw BEAM, and moving a decoded module through the existing pending/current/old
generation transactions. The scheduler will continue to supply the VM's atom
and BIF bindings and to own `on_load` execution and dispatch publication.

The CLI runtime-archive build and generated-project assembly will produce and
carry the artifact. `dreamvm-build` remains the application-archive packer;
`dreamvm-native-code` remains the native ABI and AOT artifact owner.

### Separate deterministic artifact

The initial image is a sibling build artifact, not an entry inside the runtime
ZIP. This avoids a circular identity in which an artifact contains the digest
of the archive that contains it, and it leaves the original BEAM entries
available for fallback and reflection.

The first envelope uses:

- the eight-byte magic `DREAMBI\0` and exact schema version 1;
- little-endian fixed-width integers and `u64` lengths and offsets;
- length-delimited sections with checked hard bounds before allocation;
- a SHA-256 over the canonical body for corruption detection; and
- canonical source and module ordering, independent of hash-map iteration,
  allocation addresses, host paths, and timestamps.

Before 1.0 the decoder accepts only its exact schema versions. It does not
accumulate compatibility shims for old internal images. Checksums detect stale
or damaged input; they are not signatures or an untrusted-code security
boundary.

The header records the envelope, IR-wire, lowering-semantics, atom-plan,
BIF-binding, literal/ETF, and type-fact projection schema versions plus the
exact supported OTP release. Its ordered source table identifies each input by
role, virtual root, and SHA-256 of the exact compressed archive bytes.

Schema version 1 closes the source-role vocabulary to `OtpRuntime = 1` and
`ElixirRuntime = 2`, in that canonical order. Unknown tags are format errors.
Application images remain deferred and therefore have no reserved permissive
tag; adding them requires an explicit schema decision and version bump. Entry
paths use the runtime archive's existing canonical rule: nonempty relative
UTF-8 with `/` separators, no leading or trailing slash or backslash, and no
empty, `.` or `..` component. Virtual roots use the corresponding absolute
form with exactly one leading slash and the same component restrictions.

The module directory is keyed by `(source ordinal, normalized archive entry
path)`, not by module name alone. Each entry records:

- `RawBeamSha256` for the exact accepted BEAM entry;
- `LoadedModuleInfo`, including OTP MD5 and the optional arity-zero `on_load`
  MFA;
- the source `Type` chunk version needed to reapply the live type-fact policy;
- the atom-admission plan; and
- the offset, length, and digest of the relocatable module payload.

Duplicate locators, unsafe paths, non-canonical ordering, overlapping payloads,
contradictory module identities, and counts or lengths beyond the defined
limits are typed format errors.

### Relocatable IR boundary

The module codec never serializes the Rust enum discriminant or memory image.
Every instruction and secondary value receives an explicit wire tag and
checked field encoding. Atom-bearing fields refer to an artifact-local atom
dictionary. Direct BIF references use canonical MFA identity. Literals,
attributes, compile information, and native-record defaults initially use a
deterministic ETF representation. Functions, exports, source locations,
records, and type facts use explicit schemas; sparse facts are ordered by
instruction offset and operand role.

The decoder omits and rebuilds data derived from immutable module contents:
label offsets, dense `select_val` indexes, function/export/lambda indexes,
external-call caches, and JIT skip maps. It never persists a packed atom index,
`BifRef`, process-BIF slot, module-table snapshot, code epoch, synthetic
generation, native entry, pointer, or allocation identity.

The decoded module receives the loader-owned raw source identity from its
directory record. The module name and MD5 in executable metadata must agree
with `LoadedModuleInfo` before the candidate can enter a code-load transaction.

### Atom admission and BIF rebinding

Image generation wraps the real lowering `AtomLowerer` and records canonical
UTF-8 atom names in first-admission-attempt order. It does not reconstruct that
order later by walking the finished IR: lowering also visits metadata and ETF
terms, and some raw encounters do not survive as instruction fields.

Loading one image module replays only that module's plan through the live VM
atom table. The remaining decode uses the already-bound dictionary and cannot
admit an unlisted atom. The image is never walked eagerly to populate the
whole VM. This preserves the successful raw-lowering order and the partial
admission visible when a bounded atom table fills.

No numeric BIF handle survives generation. Required direct BIF MFAs are
resolved before atom admission; a missing required binding makes the image
entry inapplicable. External-call static and process fast slots are re-derived
from their MFA. A `nif_start` interception is also reconstructed from the
containing function's MFA against the current VM, so linked native coverage
remains a bind-time decision.

Relocatable-IR schema 3 preserves the complete ordered BEAM import table as
runtime linkage input outside reflection metadata. It also retains schema 2's
`nif_start` rule by canonicalizing the
function-head plain and intercepted forms to one wire marker. Destination
binding derives both the live handle and arity from the containing MFA; no
producer-side native-coverage decision survives in the artifact.

The envelope deliberately does not fingerprint the whole BIF inventory. An
unrelated linked native crate or a generated cost overlay must not invalidate
an otherwise usable OTP image. Reduction costs remain owned by the live BIF
and NIF tables because the relocatable IR does not embed them. If future IR
lowering depends on a global inventory property, that property must become an
explicit applicability dimension before such lowering ships.

The original `Type` chunk version travels with each module. Binding applies
the current type-fact trust policy, including discarding encoded facts when
the diagnostic type-fact opt-out is active, rather than silently overriding a
live runtime choice.

### Code-path admission and fallback

A boot image is optional pre-lowered data attached to an exact embedded
archive; it is not a `CodePath` entry. The ordinary ordered resolver selects a
source first.
Only when that selection names the exact paired archive handle and normalized
entry may the corresponding image module be considered. Filesystem paths,
`-pa`, `-pz`, configured paths, `.ez` archives, escript primary archives,
dynamic path changes, and explicit byte loading therefore keep their existing
precedence and bypass rules.

Envelope, source, module, required-BIF, and symbolic payload validation occurs
before atom admission. A missing, stale, corrupt, incompatible, or
inapplicable image records a typed diagnostic and reads the same selected raw
BEAM entry. It does not continue to a later code-path source. The selected
source and loaded filename remain exactly what ordinary resolution reported.

An atom-cap failure is a real module-load failure rather than an image-format
failure; after admission begins the loader does not retry raw BEAM merely to
repeat the same side effects. The first format does not support image-only
runtimes. A valid raw runtime remains usable when its optional image is
rejected, while a configuration with no valid fallback is rejected.

After successful binding, the code server uses the same stage, `on_load`,
commit, abort, reload, delete, and purge paths as raw lowering. Raw BEAM remains
available for `get_object_code`, reflection that reads the source artifact,
tracing and diagnostics, deoptimization provenance, and future reloads.

### Relationship to AOT

Boot images and AOT share `RawBeamSha256` and exact runtime-source provenance.
They do not contain or reference one another. The boot-image schema has no
native symbols, target profile, object code, helper table, or `CodeCtx` field.
A later assembly may carry both artifacts, and each must continue to work when
the other is absent.

### Documentation classification

This began as an internal future-capability decision. Generated executables
now build, carry, select, fall back from, and execute the image under
differential coverage, so the public assembly guide explains its contract and
measured result without exposing internal campaign tracking. Because the
quiet-host experiment rejected production activation, public documentation
must describe the image as dormant optional pre-lowered data rather than as an
accelerator or supported user-facing switch.

## Implementation sequence

1. Land this ADR and the `dreamvm-boot-image` scope before code.
2. Add the exhaustive one-module codec and recording atom plan in
   `dreamvm-ir`; keep it unconsumed by runtime loading until all current
   instruction and metadata variants round-trip.
3. Add the sans-I/O envelope crate over opaque relocatable module payloads.
4. Add exact embedded-source selection, validation, typed fallback, and normal
   generation transactions in the code server and scheduler boundary.
5. Generate the image from the finalized runtime archive, carry it beside that
   archive through generated projects, and expose rejection through maintainer
   diagnostics.
6. Enable it for the fixed embedded boot set only after raw/image differential
   coverage, then measure startup, size, hashing, page-fault, and RSS effects.

Application images, parallel admission, and AOT composition are not part of
the first runtime slice.

Steps 1-5 and the initial fixed embedded-runtime activation were implemented.
OTP and Elixir artifacts still carry the exact sibling image, configured
archive/image mismatches fail assembly, and explicit pre-mutation admission
retains typed same-source raw fallback. Step 6's quiet-host comparison
(historical 2026-07-22 run log retained in Git history) completed and rejected
current activation: it regresses the central same-binary
startup row, instructions, and RSS. No startup-performance claim or extension
beyond the fixed OTP boot set follows from this implementation. Production
stock and generated bundles therefore leave the image detached; a hidden
stock-CLI seam attaches it only for maintainer comparison. The deterministic
producer and carriage remain dormant pending cleanup or a separately evidenced
redesign.

## Deferred policy and optimization

The following remain deferred after the initial format's negative measurement:

- application sidecars and disk or process-global caches;
- compression, chunking, memory mapping, zero-copy views, literal deduplication,
  and a non-ETF literal codec;
- parallel module preparation or atom admission;
- cross-OTP decoding and pre-1.0 schema compatibility;
- image-only runtimes or removing raw BEAM entries;
- signatures, remote artifact trust, and runtime-loaded sidecars;
- post-boot process snapshots, CRIU, and Firecracker restore; and
- combined BootImage/AOT packaging or selection policy.

These are measurement or product-policy questions. They do not weaken the
source, binding, code-path, and fallback contracts above.

## Consequences

- The serialized representation is portable across VM instances without
  freezing the interpreter's hot Rust layout.
- Code-path shadowing and hot-code lifecycle remain single-source contracts
  rather than acquiring a second module table.
- The raw runtime archive remains larger than an image-only design, but it
  provides the required fallback and observable source behavior.
- Symbolic rebinding adds cold decode work, but avoids stale VM-local indexes
  and unnecessary invalidation from unrelated native or cost changes.
- The first consumable codec must be exhaustive. That slice is larger than a
  one-op prototype, but prevents a partially supported image from becoming a
  silent boot-compatibility boundary.
