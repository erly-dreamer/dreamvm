# dreamvm-nif

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

- Layer: 5
- Companion proc-macro crate: `dreamvm-nif-derive`

## Purpose

`dreamvm-nif` is DREAM's typed Rust/BEAM conversion layer. It owns the traits
and borrowed term view used by native functions, typed services, messages,
imports, and default-composition application environment access.

Most application code reaches this surface through `dreamvm-native`:

```rust
use dreamvm_native::prelude::*;

#[derive(Encode, Decode)]
#[term(tuple)]
struct Point {
    x: i64,
    y: i64,
}
```

The crate also remains usable directly by lower-level DREAM components that
cannot depend on the SDK facade.

## Public API

- `Encode` writes a Rust value through the opaque default `TermBuilder` sink.
  In the selected composition, same-thread code seals a move-only
  `SelectedEncodeRecipe`, while off-thread imports and eval first retain the
  exact `Send` Rust value in `SelectedEncodeSource`. The scheduler alone turns
  that source into a destination-neutral recipe after bounded admission.
- `Decode` produces an owned Rust value from `TermRef<'_>` in the default
  composition. In the selected composition, `OwnedDecodeSession<T>` advances
  source projection and typed decoding under an explicit work budget.
- `SelectedSemanticTermDocumentSession` is the selected escape from an
  already-owned BEAM value into an immutable, source-free host document. Each
  call attempts one fixed positive slice, returns the same move-only session
  on pending or capacity work, and returns the exact `OwnedTerm` source beside
  either the completed document or a typed rejection. Capacity requests and
  an exhausted total-work bound can return without charging source work. The
  document implements canonical BEAM-value equality, ordering, hashing, and
  selected encoding.
- `DecodeRef<'a>` borrows data such as `&'a str` or `&'a [u8]` without copying
  in the default composition. It is intentionally absent from the selected
  surface because no process-heap borrow may escape a native call slot.
- `ConvError` retains the nested field or element path, while `ConvErrorKind`
  provides the structured expected and received shapes for callers that need
  to inspect a failure. `ConvErrorPathSegment` makes each field, index, map-key,
  and map-value step matchable without parsing display text. A doc-hidden
  generated-code seam combines that retained detail with the declared Rust
  parameter type in the EEP-54 argument map used by application `#[bif]` shims,
  without changing the `badarg` reason.
- `Inspect` produces the developer-facing state view used by native process
  inspection.
- `#[derive(Encode, Decode, DecodeRef, Inspect)]` implements those traits for
  protocol types. Generic derives bind the field types that actually cross the
  boundary, so a wrapper can provide an unconditional codec without forcing
  the same bound onto its marker parameter. Redacted inspection fields need no
  codec implementation.
- Borrowed `str` encodes directly as a binary, and borrowed `[T]` encodes
  directly as a proper list, without an intermediate owned Rust container.
  A borrowed `[u8]` therefore follows list semantics rather than binary
  semantics.
- `Bytes` is an owned BEAM binary with slice access and an explicit
  `into_vec` handoff. `ByteList` is the corresponding explicit owned proper
  list of byte integers. `Vec<T>`, including `Vec<u8>`, is a proper BEAM list. A
  derived field containing `Vec<u8>` requires `#[term(byte_list)]` to confirm
  that the integer-list shape is intentional; `Bytes` remains the only owned
  binary codec. Both wrappers implement `Borrow<[u8]>`, so maps and sets can be
  queried with a byte slice without allocating a wrapper key.
- `IoData` decodes binaries, byte lists, and nested iodata into a flattened
  buffer exposed through slice traits and `into_vec`. `into_bytes` moves that
  flattened buffer into the encodable binary type without copying it. It uses
  the same borrowed-slice collection lookup as the owned byte wrappers.
- `Resource<T>` and the resource derives expose typed native resources.
  Selected encoding stages the exact resource allocation in the destination
  plan. Selected top-level decoding projects the same allocation from the
  owned Fragment root in one bounded step, preserving type and closed state.
  Nested resources cannot enter the source-free semantic decode document and
  therefore do not yet decode through a containing struct or collection.
- `decode_arg` and `encode_return` bridge synchronous BIF signatures to the
  typed codec. Application code normally imports them through `dreamvm-native`.
- `#[beam_module]` declares typed calls from Rust into BEAM modules.
- `#[app_env]` declares typed application environment readers in the default
  owning-term composition.

Current production exposes doc-hidden raw-term helpers for DREAM's dispatch and
derive implementations. They are implementation seams, not part of the native
author API, and V1a deletes them when generated dispatch adopts the scoped
builder boundary below.

## Ownership model

`TermRef<'a>` is the only public borrowed value view. Its lifetime is tied to
the `TermScope` for a native call, received delivery, or owned Fragment. It is
a copyable, non-`Send`, non-`Sync` handle containing one private execution word
and a scope borrow. It implements `DecodeRef<'a>` and may therefore appear as
an open field inside a derived borrowed view without copying or exposing the
packed word. Exact equality, ordering, hashing, and `cmp_arith` work directly
on the view, so local comparison and collection lookup do not require an owned
copy.

`BifArgs<'a>` borrows the private argument-word slice and one `TermScope`; it
projects individual `TermRef` values on demand rather than materializing a
wider handle array. `TermBuilder<'a>` belongs to an explicit native-call or
destination context. Encode and return paths build through it, and a
synchronous result is installed before the call brand ends. The VM's private
`ExecutionWord` and current packed `dreamvm_term::Term` type do not appear in
author-facing signatures.

`OwnedTerm` is exactly a portable small integer, atom, or nil, or one root in
a shared sealed Fragment. Every compound or boxed value is Fragment-backed,
including external resources retained by its manifest. It can be built from
any `Encode` value, borrowed as `TermRef`, explicitly shared by cloning, and
decoded later. Its exact BEAM equality, ordering, and hashing make it usable as
a Rust collection key. Cross-VM construction rebuilds through the destination
factory and never reinterprets source storage.

The selected boundary removes ambient arena construction and the doc-hidden
`from_raw`, `into_raw`, `from_off_heap`, and `into_off_heap` style escapes.
`OwnedTerm` is the canonical source owner. `OwnedDecodeSession<T>` owns that
source, an opaque bounded visit cursor, and generated decoder state. Every
pending, capacity, or failure outcome returns the exact session or source, so
a scheduler can retry without walking or rebuilding the graph again.
For a top-level `Resource<T>`, the session uses a direct root projection
before source-free visitation. It charges one work unit, returns the exact
source on success or failure, and clones only the manifest-joined
`ResourceRef` for the typed handle.

An application that must keep an open-ended selected value as a Rust-side key
uses `SelectedSemanticTermDocumentSession`. The completed document contains
only canonical identities and immutable host storage. It has no resident root,
heap owner, or runtime capability. Maps compare and hash by canonical BEAM map
semantics rather than insertion order, and small and arbitrary-precision
integers use one exact integer order. Dropping an unfinished session or source
retires its exact owner under panic containment. A magic-reference recovery
association may already have been published by a completed bounded source
projection; it is a weak recovery hook, not another value owner.

Selected encoding has two purpose-specific owners. Same-thread fiber code
produces `SelectedEncodeRecipe { owned_roles, plan }` directly. Off-thread
async and blocking imports instead carry `SelectedEncodeSource`, which owns the
exact `Encode + Send` Rust value and contains no destination-local plan. After
the scheduler admits that source to its bounded FIFO, it forms the immutable
canonical roles and the enclosing plan. Admission rejection returns the exact
source, and a later preparation rejection retains both the source and every
role already formed. The scheduler imports those roles and installs the plan
under one exact destination term scope, then detaches the single result before
publication. No public selected codec signature contains `Term`,
`OffHeapTerm`, `TermRef`, `ExecutionWord`, a root identifier, or a resident
borrow.

Generated `#[beam_module]` wrappers follow the same split. Async and blocking
wrappers hand `SelectedEncodeSource` values to their installed host, and fiber
wrappers keep local `SelectedEncodeRecipe` values. Their return and exception
values arrive as `OwnedTerm` and advance a bounded lexical decoder. The inline
raw import implementation exists only in the default composition.

The default codec remains source-compatible and retains borrowed `DecodeRef`
and its scoped builder. This split is deliberate: default native calls may
borrow for one call, while selected async and fiber continuations retain only
canonical owners, semantic decoder state, or destination-owned recipes.

## Wire shapes

The derives use these default shapes:

| Rust value | BEAM term |
| --- | --- |
| Struct | map with atom keys |
| `#[term(tuple)]` struct | tuple |
| Enum unit variant | atom |
| Enum data variant | tagged tuple |
| `Vec<T>` / `[T]` | proper list |
| `ByteList` | proper list of byte integers |
| `Bytes` | binary |
| `String` / `str` | UTF-8 binary |
| `()` | empty tuple `{}` |
| `Option<T>` | value or `nil` |
| `HashMap` / `BTreeMap` | map |
| Rust tuple | tuple |

The blanket `HashMap` and `BTreeMap` rows are default-only. Selected derived
struct maps use their compile-time atom keys. Purpose-specific selected maps
must supply `CanonicalMapBuildBudget` to the doc-hidden canonical-map encoder,
so an arbitrary key ordering cannot smuggle unbounded semantic comparison work
into recipe preparation.

Struct map decoding ignores extra fields. An optional struct field may be
absent and decodes as `None`. Tuple protocols have a fixed arity and should be
used when the wire format is intentionally fixed. The derives reject map
fields or same-shaped enum variants that resolve to the same wire name.
`#[term(byte_list)]` is an acknowledgement rather than a conversion: it is
accepted only on fields containing `Vec<u8>`, whose wire shape remains a proper
list of integers. A typed BIF, import, or application-environment declaration
uses `ByteList` instead; those macro-owned signatures reject direct `Vec<u8>`
arguments or returns. `Bytes` remains the only owned binary codec.

Inferred names use canonical snake case across codec fields and tags, imports,
application-environment keys, inspection maps, and resources. Acronyms remain
one word (`TCPReady` becomes `tcp_ready`), digits remain attached
(`HTTP2Error` becomes `http2_error`), and a raw identifier contributes only
its underlying name (`r#type` becomes `type`). Explicit names are used exactly
as written.

Borrowed byte slices and strings decode without copying. Encoding borrowed
values copies directly into owned term storage: `str` produces a UTF-8 binary,
while `[T]`, including `[u8]`, produces a proper list. Use `Bytes` when byte
input must produce a binary. A derived borrowed view may use several output
lifetimes; each is bounded by the source term's lifetime.

## Atom safety

Decoding never interns an atom derived from input. Field names, enum tags, and
other fixed atoms are known by the Rust type; incoming atoms are compared by
their existing identity. An unknown tag returns a conversion error containing
the accepted variants and received tag rather than growing the atom table.

## Imports and application environment

The import module and default-only application-environment module collect
macro registrations at link time. Runtime hosts implement separate doc-hidden
seams for blocking isolated calls, asynchronous isolated calls, inline apply,
and component-level application environment reads. Through `dreamvm-native`,
generated application environment accessors instead accept the same
`&mut dyn EnvOps` as an environment-aware BIF. A generated plain import uses
its declared name for the async wrapper and adds explicit `_blocking` and
`_fiber` wrappers. Each
isolated wrapper requires an explicit timeout;
generated inline imports accept only an in-scheduler host and must finish in
the current scheduler turn. They are available only in the default owning-term
runtime. The selected execution-word runtime excludes that host until generated
native statepoints can retain an exact scheduler continuation without an
owning-term bridge.
The immutable import inventory is process-wide; every VM owns a separate
`NativeImportState` for strict posture and dangling-import diagnostics. Boot
validates through the target scheduler, and every module visibility path
(explicit load, autoload, atomic load, and reload) revalidates that VM's state.
Embedded applications set the policy through `VmConfig::strict_imports`;
the default is permissive and no process environment variable is sampled by
the VM.

Default-composition application-environment accessors distinguish three
outcomes: `Undefined` for an absent key, `Decode` for a value of the wrong Rust
type, and `Lookup` when the VM could not read its live application state.
Lookup errors retain a source chain without exposing interpreter or ETS types
in the facade.

The selected term kernel does not re-export `#[app_env]`. Its legacy `ac_tab`
lookup would expose owning `Term` and `EtsRegistry` authority across the
selected boundary. Restoring this author surface requires one bounded
`ResidentEtsRegistry` lookup and typed decode continuation that retains exact
owners on every retry and terminal.

An import always returns `Result<T, ImportError>`. The declared return type is
the BEAM function's success value. `Result<T, E>` declarations are rejected
because BEAM has no universal business-error wire format; model a function's
actual tagged reply as a decodable enum instead. If the runtime returns an
invalid transport envelope, `ImportError::InvalidReply` retains the complete
unexpected value as an `OwnedTerm` rather than flattening it into display text.

## Dependencies and layering

This crate depends on the term, error, and resource foundations. It does not
depend on the scheduler, process table, or host runtime. The codec is pure
apart from term-plan construction. The default composition installs through
its scoped builder, while the selected composition leaves installation to the
consumer that owns the exact destination scope.

`dreamvm-nif-derive` is a proc-macro crate and emits paths back through
`dreamvm-nif`. Generated code used through the SDK facade must preserve the
one-dependency contract.
The selected codec exposes a hidden trait-only path so that facade derives
can resolve through the SDK while implementing these same codec traits.

## Verification

Run the focused crate tests with:

```bash
cargo test -p dreamvm-nif
cargo test -p dreamvm-nif-derive
cargo test -p dreamvm-nif --no-default-features \
  --features derive,term-heap-kernel-migration
```

The external SDK consumer and generated surface inventory run as part of
`just gate`. Conversion benchmarks live in `benches/b2b3_conversion.rs`.
