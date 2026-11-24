# `dreamvm-nif`

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`). The companion
`dreamvm-nif-derive` proc-macro crate emits code against this selected codec.

## Purpose

`dreamvm-nif` converts typed Rust values to and from canonical owned BEAM
values. Most application code reaches it through `dreamvm-native`; lower
runtime crates may use the codec directly without depending on that facade.

The ordinary API is the selected C1 owner boundary. The old raw `Term`,
`OffHeapTerm`, `ReprView`, borrowed `DecodeRef`, ambient builder, and inline
application-environment codec are retired. A codec operation has no authority
to read a process heap outside its destination scope.

## Public API

- `Encode` prepares a destination-neutral `EncodeRecipe` with exact
  owned roles and one build plan. Fiber and external process-scope code may
  form a recipe directly and move its existing inert transfer into ingress.
  Owned off-thread calls can retain the exact `Send` Rust value in
  `EncodeSource` until scheduler admission.
- `Decode` pulls from the existing checked owned-term cursor under an explicit
  work budget. It can keep the exact current node as `OwnedTerm` or
  `Resource<T>` and skip its descendants. Pending, capacity, and failure
  outcomes retain the exact source or the session that owns it.
  `SemanticTermDocumentSession` remains an explicit consumer for callers that
  need a source-free host document.
- Machine integer decoders accept canonical small and bounded bignum values
  across their Rust target range. The numeric conversion inspects at most one
  64-bit magnitude limb and retains normal target-range rejection; document
  construction remains independently budgeted.
- `ConvError` reports a typed expected/observed shape mismatch without a
  public kind or nested path API. `Bytes` is a BEAM binary and `Vec<T>` is a
  proper list. Native `ByteList` and `IoData` wrappers are not implemented.
- Generic `HashMap<K, V, S>` values use the canonical map builder. Small maps
  publish Flat storage; larger maps publish a HAMT whose key routes also apply
  when the result is nested inside another map key. Decoding
  retains partial keys, values, and output across bounded child steps and
  fallible storage admission. Derived named structs scan atom keys once in
  input order and skip unknown values without decoding their descendants.
- `Resource<T>` and the resource derives expose typed native resources.
  Selected decoding projects each requested resource from the retained source
  and its manifest. Resources work at nested fields and in containers without
  putting resource authority into `TermDocument` or portable ETF.
- `OwnedTerm` implements both `Encode` and `Decode`. It retains an arbitrary
  exact source node, including a persistent Store map edge, so derived open
  payloads can cross map-backing boundaries. Store edges are materialized
  through the existing owner-import admission path before installation.
- `#[beam_module]` generates isolated blocking, async, and fiber imports.
  Explicit `#[import(process)]` generates exclusive Async, Thread, Fiber and
  borrowed service-init wrappers. Generated argument guards seal a proper argument list
  under the original VM identity and independently retire source fields before
  suspension. Generated `_prepare` retains that guarded recipe in a
  typed `ProcessImport<T>` for serialized service actions, without a callback
  borrow. Runtime adapters reuse the existing Prepared apply transfer; NIF owns
  no scheduler endpoint or second resolver.
  Each import transfers destination-neutral sources or recipes and decodes
  the exact `OwnedTerm` reply. The generated import inventory is immutable;
  each VM owns its own validation state.
- `BeamCohortEncode` encodes 0- through 16-argument Rust tuple cohorts (`()`,
  `(A0,)`, ..., `(A0, ..., A15)`) directly onto a `BifCtx`, `RegionOwner`, or
  `SPACE_DETACHED` `ImportArgPack` without intermediate AST allocation, checking
  `Mfa.arity` before encoding a single word (`mfa!` constructs `erly_symbols::Mfa`
  values cleanly).
- `DecodeFailure` preserves the exact returned `OwnedTerm` (`raw_term` and
  `fallback_decode::<T>()`) alongside a bounded field/index path (`expected i64
  at .items[3].price, got atom 'nil'`) tracked lazily on `Err` with zero
  happy-path allocations, so callers inspect or recover from malformed BEAM
  return terms without re-running side-effecting BEAM functions.
- `BeamModuleImportDeclaration`, `registered_beam_module_imports`,
  `BeamExportMismatch`, and `BeamExportVerificationError` back boot-time export
  and arity verification (`verify_beam_module_exports`) across linked
  `#[beam_module]` declarations.
- `typed_bif` (`TypedBifRaiseError`, `TypedBifOut`, `TypedDirtySchedule`, and
  `run_typed_dirty_bif`) backs `#[bif(typed)]` zero-alloc `TurnDecoder` argument
  projection, autoref return lowering, and `SPACE_DETACHED` `dirty_cpu` /
  `dirty_io` worker-pool offload.

## Ownership and safety

`EncodeSource` owns one Rust value and has no destination-local plan.
The scheduler turns it into canonical roles only after bounded admission.
Preparation failure returns the source and all roles already formed.
The same-pid argument producer can prepare through a borrowed source seam,
retaining the original Rust value while catching encoding. It retires that
source independently from formed recipe roles outside resident loans; this
does not change the existing consuming seal contracts.
Destination-aware sealing preserves local PID, reference, and port authority
only in the receiving VM. Foreign typed identities become external canonical
values retained by that VM. This conversion does not import foreign owned
roots or reclassify an external value as local from matching node fields.
`EncodeRecipe` is move-only; the destination owner installs it in one
term scope. Neither public path exposes an execution word, root identifier, or
resident borrow. The Rustler call-document encoder installs constructed lists
and maps through the same destination-owned cons and canonical-map builder as
bounded decoded documents. Bounded document wrappers normalize to the same
node visitor before scalar or container dispatch, including original callback
arguments retained in exception recipes. A constructed magic reference transfers its
retained payload through the destination's magic-reference builder.
Retained binary document windows use the existing binary-range builder, so
large subbinaries preserve the original allocation while small checked ranges
copy. An unchanged native-resource binary preserves its resource lease even
when its visible payload is small or empty.

`OwnedDecodeSession<T>` owns its exact source, the checked visit cursor, and
decoder state. Its bounded steps never invent a replacement owner on retry.
Custom decoders use that same cursor, not a second traversal authority.
Accepted retained roles share the canonical immutable backing and manifest.
A small compound opaque child may consequently keep a sibling resource,
binary, or fun alive until the last owner is dropped. Inline integers and
atoms do not retain sibling backing. A completed `SemanticTermDocument`
contains only canonical identities and immutable host storage, so it cannot
grant a process-heap projection. Magic-reference recovery publishes only
after typed decoding succeeds; that weak association is not another value
owner.

Aligned `Bytes` and `String` inputs retain the exact pending binary range
before pruning its unvisited chunks. Output reservation precedes that change;
copying advances in bounded byte blocks, including after a parent has inspected
the begin event. Unaligned sources retain the ordinary checked chunk stream.
`String` validates the complete copied vector as UTF-8 at completion; bounded
copying does not establish incremental UTF-8 validation.

Typed decode errors preserve the exact source. `OwnedDecodeSession::drive`
returns it with `OwnedDecodeRejection`; host call, eval, Fiber, and import
errors carry it in their decode variants so a caller can inspect or retry the
conversion without running BEAM code again.

## BEAM shapes

| Rust value | BEAM value |
| --- | --- |
| Struct | map with fixed atom keys |
| `#[term(tuple)]` struct | tuple |
| Enum unit variant | atom |
| Enum data variant | tagged tuple |
| `Vec<T>` | proper list |
| `HashMap<K, V, S>` | map with encoded keys and values |
| `Bytes` / `String` / `str` | binary |
| `()` | empty tuple |
| `Option<T>` | value or the atom `nil` |

A `Vec<u8>` field requires `#[term(byte_list)]` to acknowledge its list
shape. `Bytes` is the owned binary codec. Incoming map fields beyond those
required by a struct or named enum variant are ignored; an optional field may
be absent. Unknown enum tags return a conversion error without atom admission.
Only the atom `nil` represents bare `None`; the empty-list term remains a
value, so `Some(Vec::new())` round-trips as `[]`.

## Dependencies and verification

The crate depends on term, error, and resource foundations, never on the
scheduler or host runtime. `dreamvm-nif-derive` emits paths back through this
crate. Runtime owners provide actual destination installation and BEAM
execution.

Focused selected codec and derive tests cover recipes, bounded decoding,
resource projection, import envelopes, and owner retention. Runtime import
behavior is checked with real `.beam` fixtures and pinned OTP evidence. Run
narrow affected checks during integration, then the workspace gate, nextest,
and one final preflight for the accepted C1 candidate.

Selected callback documents materialize their canonical Port scalar through
the existing destination builder, preserving the original identity and VM
qualification supplied by the owning callback admission.

The scheduler's complete owner-transfer consumer moves destination-neutral
selected encoding recipes through opaque inert custody. The original owned
roles and prepared build plan remain intact; custody supplies no process scope
or destination authority. Recipe cohorts preadmit forward and inverse vectors
before withdrawal or heap receipt consumption. Source rollback restores the
same original empty vector allocation and exact recipe order without allocation.

Callback map materialization publishes the receiving VM's canonical atom-rank
layout. Portable callback documents may use lexical atom-name order; diagnostic
map child ordinals after materialization follow the receiving registry. Tests
check exact key/value association and receiving ranks rather than assuming those
two orders coincide.

`core_codec` and `#[derive(BeamEncode, BeamDecode)]` (also emitted alongside
`#[derive(Encode, Decode)]` when `#[term(core_codec)]` is present) provide
direct zero-staging `BeamEncode` and `BeamDecode<'a>` paths over
`dreamvm-core-heap` and `dreamvm-core-bif`. `TermSink` writes directly into
caller `BifCtx` young words, `RegionOwner` heaps (`HeapMutSink`), inline
four-word packets, or `SPACE_DETACHED` slabs (`owner_into_detached_slab` /
`copy_detached_slab_into_heap`) without intermediate build plans, while
`TurnDecoder` reads `'turn`-branded words directly with `O(1)` per-VM
`AtomTable::table_id()`-keyed `CachedAtomKey` lookups, a one-slot keys-tuple
inline cache for flat-map structs, zero-copy `&'a [u8]` and `&'a str` slices
over reference-counted binaries, and stack scratch buffers for small heap
binaries. `BifEnv` (`CoreBifEnv`) exposes symmetric `BifEnvDecode::{decode, encode}`;
`Bytes` and `ByteList` share unified slice/collection traits; `BeamException`
and `ImportError` preserve structured `OwnedTerm` exception reasons; all 17
`erly_etf::Term` variants implement direct stack-safe `BeamEncode`, `BeamDecode`,
and `Inspect` without ETF byte serialization; and `ImportArgPack` stages up to
8 immediate `#[import]` arguments inline or packs compound arguments into a
single multi-root `SPACE_DETACHED` slab.
