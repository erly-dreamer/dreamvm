# 02 -- Terms and the codec: one derive surface, honest costs

The conversion layer is ONE canonical, derive-driven codec. Protocol
types are plain Rust structs and enums; derives compile them to
canonical BEAM shapes; the same definition serves every tier, every
caller, and the test facade. The ecosystem lesson driving this (from
the most-cited pain in the incumbent Elixir<->Rust bridge): never force
shadow/adapter types, and make every copy visible in a signature.

## The view and ownership model

```
TermRef<'a>     -- THE borrowed view. Read-only, Copy, word-sized.
                   'a == the lifetime of its BACKING:
                     - a call slot / current heap  => borrows &'a Env
                     - a received message          => borrows &'a Delivery
                     - a detached term             => borrows &'a OwnedTerm
OwnedTerm       -- owning, heap-independent (detached off-heap), Send.
                   The only term shape that may cross threads or live
                   across a suspend.
```

**The law: borrow lifetime == backing lifetime.** There is no public
bare `Term` word in the interop API. A borrowed view is always
`TermRef<'a>` (or a decoded borrow like `&'a [u8]` carrying the same
lifetime), and its `'a` names the thing that keeps the bytes alive.
This single rule is what makes the fiber tier sound (see
`03-env-and-suspend.md`): slot-backed borrows are lifetime-invalidated
by any suspend, while message-backed borrows survive suspends because
their backing is detached storage no collection moves.

(The VM-internal `Term(u64)` word continues to exist below the
boundary; it is `Send` by auto-derivation and owning by convention --
which is exactly why it is not exposed. The public surface exposes
views and detached owners only.)

## The decode/encode traits

```rust
pub trait Decode: Sized {                    // owned output -- tier-portable
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError>;
}
pub trait DecodeRef<'a>: Sized {             // borrowed output -- zero-copy
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError>;
}
pub trait Encode {                           // ambient-arena construction
    fn encode(&self, b: &mut TermBuilder);   // TermBuilder: opaque public sink
}
```

(B1 LANDED SHAPE, 2026-07-11: the traits + `TermRef` + `TermBuilder` +
`ConvError` live in `dreamvm-nif`, reworked in place from the shipped
`FromTerm`/`IntoTerm` pair. Two doc-hidden internal seams exist below
the public surface -- `TermRef::new/raw` and
`encode_to_term`/`EncodeExt::to_term` -- for the dispatch layer, the
derives, and first-party bif crates; they are not the public API. One
cost note: an owned buffer (`Bytes`/`String`) encoding under `&self`
copies into the term arena -- the visible-copy rule killed the SILENT
borrowed-bytes copy. B2 LANDED the owned-handoff refinement: a by-value
`Encode::encode_owned(self)` seam (driven by `send`/`reply`/`call` when
they own the payload, surfaced as `EncodeExt::into_term`) MOVES the
buffer instead of cloning -- proven by the b2b3 bench asserting a
strictly smaller alloc count than the `&self` path. The `#[bif]` macro
dispatches decode syntactically: reference-typed args via `DecodeRef`,
owned via `Decode`.)

(`TermBuilder` is the opaque construction sink -- the internal term
word never appears in a public signature, keeping the "no public bare
term" rule airtight. Authors rarely call `encode` directly; it is
invoked by `send`/`reply`/`call` and the derives.)

- `Decode` produces owned values (`String`, `Vec<T>`, structs) and is
  the portable bound: a message handler generic over `Decode` runs
  unchanged on fiber, async, and thread tiers.
- `DecodeRef<'a>` is the zero-copy fast path (`&'a str`, `&'a [u8]`)
  and is honestly tier-bound: you can only borrow where a backing
  exists. An async-tier handler that wants `&str` instead decodes
  `String` -- the non-portability is a truthful ownership statement,
  not trait-geometry accident. (GAT-unified designs were evaluated and
  rejected: an output type that changes per tier just moves the
  portability problem into every handler body.)
- The canonical spelling on a protocol type is
  `#[derive(Encode, Decode, DecodeRef)]` (list what you use;
  `DecodeRef` compiles only when every field supports borrowing and
  errors otherwise), with `#[term(...)]` as the attribute namespace
  for shape overrides. Call shapes add `Request` to the SAME cluster:
  `#[derive(Encode, Decode, Request)] #[reply(Route)]` -- adopted for
  consistency (all protocol metadata lives in one derive+attr line),
  replacing the lone hand-written `impl Request` block. One derive
  line on one protocol type; no parallel type for the boundary.

Encode-side honesty (a found defect to fix, not inherit): the current
typed layer's `&[u8]` encode secretly copies. The codec makes the copy
visible -- encoding borrowed bytes takes an explicit `.to_vec()` /
`Bytes` handoff, or uses a binary-builder that owns its buffer. "Cost
legible in the signature" applies to both directions.

## Canonical shapes (frozen conventions)

- **struct -> map** (default). Elixir structs are maps; map-shaped
  protocols tolerate field addition -- and the concrete mechanism is
  FROZEN (macro-spike): an `Option<T>` field decodes an ABSENT map key
  as `None`, so adding fields on either side is non-breaking by
  construction. `#[term(tuple, tag = "point")]` opts into record-style
  tagged tuples where the wire shape is fixed; `tag` defaults to
  `snake(TypeName)` when omitted (wire-visible, blessed explicitly).
- **enum -> tagged tuple / bare atom** (unit variants). This is what
  idiomatic Erlang protocol messages already look like. Variant atoms
  are minted at EXPANSION time on the host side -- never from decoded
  input.
- `#[term(untagged)]` -- a decode-ONLY union over structurally distinct
  alternatives (protocol multiplexing). Decode-only because untagged
  encoding is ambiguous by construction; variants must be NEWTYPE
  (exactly one unnamed field -- structural decode targets the inner
  type); a term matching no variant is the open-world case
  (`04-messaging.md`).
- Encodings are canonical ETF-compatible shapes, so cross-node transit
  is free and byte-faithful.
- **Diagnostics are part of the codec contract** (macro-spike): the
  traits carry `#[diagnostic::on_unimplemented]` messages (e.g.
  `DecodeRef` explains "this type only produces owned values" with the
  fix), so misuse reads like documentation -- the technique is adopted
  project-wide for every public interop trait.

## Identity and safety rules

- **Atoms are never minted from decoded input.** Atom -> enum decode is
  lookup-only (`existing_atom` semantics; unknown atom = decode error),
  and `Encode` interns only the fixed variant-name set at registration.
  Untrusted input cannot grow the atom table through the codec, by
  construction. (OTP's own `enif_make_atom` is unbounded and its table
  overflow is a hard VM crash -- this is a deliberate improvement.)
- **`Mfa` resolves at call time**, so imports are hot-reload-aware.
- Pids, refs, ports decode to opaque identity types; resources compare
  by identity and never serialize (unchanged from the substrate).

## Scalar and container coverage (v0.8 scope)

The re-derivation audit found the shipped typed layer covers scalars
and `Vec<u8>` only. v0.8 completes the set; the gaps below are sized
in `10-increments.md`:

- **Containers (the demo-blocking build):** `Vec<T>` <-> proper list,
  tuples `(A, B, ...)`, `Option<T>` (none-atom convention documented),
  `HashMap<K, V>`/`BTreeMap` <-> map. Without these a native function
  cannot return `Vec<Token>` as an Erlang list; nothing else in the
  story works around that. (B2 LANDED, 2026-07-11. **The `Vec<u8>`
  binary carve-out is retired:** a blanket `Vec<T>` proper-list impl and
  the shipped `Vec<u8>`-as-binary impl cannot coexist in stable Rust --
  `u8: Decode`, so the two overlap and there is no negative-bound /
  specialization escape. Since the demo-blocking requirement is the
  generic `Vec<T>` list, coherence FORCES the resolution: `Vec<T>` is
  the list container -- a byte vector is a LIST of small integers -- and
  owned binary is a dedicated `Bytes(Vec<u8>)` newtype, exactly the
  `serde_bytes::ByteBuf` split. `String` stays a binary; `&[u8]`/`&str`
  stay the borrowed-binary set. `Bytes` also carries the encode-side
  owned handoff below. `Option<T>` here is the BARE-VALUE container --
  `None` <-> the atom `nil` (matching Elixir's `nil`) -- distinct from a
  derived struct FIELD `Option<T>`, which is the absent-key mechanism.
  Map keys are DATA decoded via `Decode` -- any term, not just atoms.
  `DecodeRef` is NOT implemented for `Vec<T>` / the maps / the bignum
  targets: they own their output by construction, so the honest borrow
  is at the element; tuples and `Option` DO borrow and carry it.)
- **Bignums:** the term representation is already full arbitrary-
  precision (the interpreter computes with `BigInt` today); the codec
  adds `i128`/`u128`/`BigInt` targets so typed decode stops truncating
  at word width. Small, and it retires a claimed correctness gap that
  turned out to be a facade gap. (B2 LANDED: `i128`/`u128` route through
  the fixed-width narrow/`ToPrimitive` path; `BigInt` is the unbounded
  `Decode`/`Encode` target. Encode demotes to an immediate smallint when
  the value fits i61.)
- **iodata / charlists:** an `IoData` decode target that accepts
  binary, charlist, or nested iolist and flattens via the existing
  iolist machinery. Elixir passes iodata constantly; a codec that only
  takes binaries fails idiomatic callers. (B2 LANDED, decode-only. The
  bif-erlang iolist walkers live ABOVE `dreamvm-nif`'s layer and each
  reimplement the walk locally -- there is no lower primitive to reuse
  -- so `IoData` flattens with its OWN iterative, explicit-work-stack
  walk matching the OTP `iolist()` grammar byte-for-byte, including the
  permitted binary tail. Iterative so a 10M-deep nest cannot overflow
  the native stack.)
- **Erlang funs:** received funs decode to a callable handle invoked
  through `Env` (`apply` -- the substrate path already exists);
  documented with the same cost/fault contract as inline imports.
- Deferred (documented, with triggers): sub-binary/bit-level decode
  targets; `#[term(untagged)]` structural-overlap lint (the first
  ambiguous-union bug report triggers it).

**Owned-type wire convention (FROZEN, B2 -- state it loudly):**

| Rust                    | Wire shape                     |
|-------------------------|--------------------------------|
| `Vec<T>` (incl. `Vec<u8>`) | proper list `[..]`          |
| `Bytes` / `&[u8]`       | binary `<<..>>`                |
| `String` / `&str`       | UTF-8 binary                   |
| `(A, ..)`               | tuple `{A, ..}`                |
| `Option<T>` (bare)      | value, or the atom `nil`       |
| `HashMap`/`BTreeMap`    | map `#{..}` (any-term keys)    |
| `i128`/`u128`/`BigInt`  | integer (bignum)               |

`Vec<u8>` is a LIST of integers, not a binary -- byte buffers want
`Bytes`. Encoding a byte buffer as `Vec<u8>` is a valid-but-bloated list
(a cons cell per byte), which fails quietly; the reserved lint `DVM-L050`
(`13-lints.md`) flags it, and the `Vec<u8>`/`Bytes` `Encode` impls carry
prominent doc warnings.

## Term services (the sweep's additive wins)

Four narrow surfaces the OTP sweep promoted on design merit -- each is
something the Rust ecosystem cannot express or gets subtly wrong:

- **`OwnedTerm: Ord` -- the universal term order.** BEAM's
  heterogeneous total order (numbers < atoms < refs < funs < ports <
  pids < tuples < maps < nil < lists < binaries) is alien to Rust's
  homogeneous `Ord` -- but `OwnedTerm` is one type, so DREAM can
  implement it: `BTreeMap<OwnedTerm, V>`, `sort_by`, and range queries
  that agree byte-for-byte with `ets:ordered_set` iteration. EXACT
  (`=:=`-family) order only, source-anchored to `erts_cmp_compound`
  and differentially tested against `ordered_set` + `lists:sort`
  (this is the one comparator where silent divergence would poison
  differential tests). The coercing arithmetic order (`==`) is an
  explicit `term_cmp_arith()` -- never overloaded onto Rust operators.
- **`phash2` from Rust.** OTP's portable hash is identical across
  nodes, architectures, and versions; Rust's default hasher is
  seed-randomized by design. Exposing `phash2` lets native code join
  the SAME consistent-hash ring / sharding scheme as the BEAM half of
  the cluster, byte-identically.
- **Encode options (`term_to_binary`'s surface).** The codec's
  external encoding gains an options struct: `deterministic` (canonical
  map order -- required for hashing/signing encoded terms),
  `compressed(0..9)`, `minor_version`, `local`. Canonical-by-default
  stays; the options exist because real consumers (content addressing,
  signatures) need the guarantees by name.
- **iovec output (iodata without flattening).** OTP writes nested
  iodata via `iolist_to_iovec` -- vectored IO, no flatten-copy. The
  encode path offers the same: a term/iodata encode that yields
  `&[IoSlice]`-shaped output so a native function producing a large
  body feeds a vectored socket write instead of paying a flatten.
  (B6 adjudication: DEFERRED to the refc-binary tracking work. The
  shipped encoder is single-buffer and DREAM's binaries are all heap
  binaries -- without refc/sub-binary segment boundaries a
  multi-segment "iovec" is a single-segment costume delivering none
  of the vectored-write value. Real trigger: refc-binary tracking.)

Codec correctness rules the sweep sharpened:

- **Improper lists** (`[a|b]`) cannot become `Vec<T>`: decode REJECTS
  with a specific `ConvError` -- never a silent tail truncation.
- **Opaque stdlib representations are not wire protocols.** `queue`,
  `gb_trees`/`gb_sets`, `digraph` internals are private shapes; the
  codec grows NO structural decoders for them (that would couple to
  internals and violate the wire-protocol law). Their Rust
  counterparts are `VecDeque`/`BTreeMap`/graph crates; encode a
  conventional shape only where a BEAM caller expects one.
- **Sub-binary retention** (the `referenced_byte_size` hazard): a
  zero-copy `&[u8]` borrow -- like an Erlang sub-binary -- pins its
  whole parent binary. The documented idiom: copy small slices out of
  large parents you intend to release.
- **Atomics/counters:** the one OTP surface with an EXACT Rust twin
  (`AtomicI64` + SeqCst + `compare_exchange`). Native code uses the
  Rust primitive directly; no codec surface needed.
- **persistent_term cost model** (for the read facade's doc): `get` is
  a lock-free zero-copy read (ArcSwap-feel); `put` copies the ENTIRE
  key table and deleting/updating non-word terms triggers a global GC
  that scans every process. Read-mostly by design -- never `put` in a
  loop; writes stay on the BEAM side via eval.

## The test facade sees the same types

`dreamvm-test`'s `Vm::headless()` decodes with the same `Decode`
implementations and speaks the same `Request` types as production code
(`07-assembly.md`). One protocol definition: Elixir callers, Rust
callers, differential oracles, and unit tests all consume it. That is
the payoff of the one-codec rule.
