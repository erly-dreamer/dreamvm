# erly-etf

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols` and
`erly-term-hash`)

## What this crate is

The Erlang external term format encoder and decoder. Reads bytes
into a typed `Term`; writes a typed `Term` to bytes that
`erlang:binary_to_term/1` accepts. Reference: `~/github/erlang/otp/
erts/doc/guides/erl_ext_dist.md`.

This crate is the format leg of the BEAM toolbox: every BEAM chunk
that carries a term payload (Dbgi, Attr, Docs), every distribution
message, and every `erlang:term_to_binary/1` capture passes through
it. Per ADR 0001 it sits at layer 2 and depends only on
`erly-symbols`, the zero-dependency `erly-term-hash` algorithm
core, plus `flate2` for compressed-term decoding.

## Retained encoded bytes

`EncodedEtfChunk` retains a copied byte segment or an opaque caller-owned
immutable byte window from a validated encoder. The source exposes a stable
`AsRef<[u8]>` window and remains owned until the downstream frame retires.
A fallibly admitted exact single-element seat erases the owner without a byte
copy or a term/runtime dependency. Admission refusal returns the original
source before moving it. Copied header bytes alone permit mutable access.
This storage seam validates no ETF syntax and supplies no encoding selector.

## Scope

A `Term` enum and the `decode` / `encode` operations across it,
covering the OTP-29 tag set we need:

- **Integers.** `SMALL_INTEGER_EXT` (97), `INTEGER_EXT` (98),
  `SMALL_BIG_EXT` (110), `LARGE_BIG_EXT` (111). Bigs use a
  `BigInt { sign, digits: Vec<u8> }` with little-endian digits in
  base 256, matching the wire format. No arithmetic in this crate;
  callers that need it convert at the boundary.
- **Floats.** `NEW_FLOAT_EXT` (70). Legacy `FLOAT_EXT` (99,
  ASCII-string-encoded float) accepted on decode and widened to
  `f64`; emitted by the encoder only under `minor_version` 0 (see
  the `EncodeOpts` note below), the modern `NEW_FLOAT_EXT` otherwise.
  The `f64` is wrapped in an
  `EtfFloat` newtype that provides bit-equal `PartialEq` / `Eq` /
  `Hash` so two `Term`s that encode to identical wire bytes compare
  equal (IEEE `==` would make `NaN != NaN` and break wire-level
  equality). `EtfFloat::try_from(f64)` is the public constructor;
  it rejects non-finite values (NaN, Infinity) because OTP's
  `term_to_binary/1` never emits them and the decoder rejects them.
  `From<EtfFloat> for f64` is provided for ergonomic extraction.
- **Atoms.** `ATOM_UTF8_EXT` (118), `SMALL_ATOM_UTF8_EXT` (119)
  decoded via `Atom::from_utf8`. Legacy `ATOM_EXT` (100) and
  `SMALL_ATOM_EXT` (115) accepted on decode and widened via
  `Atom::from_latin1`. Encoder emits UTF-8 forms by default; under
  `minor_version` 0 / 1 it emits latin-1 `ATOM_EXT` (100) for
  latin-1-representable atoms, falling back to the UTF-8 tags for
  atoms with codepoints above U+00FF (matching OTP's `enc_atom`).
  `SMALL_ATOM_EXT` (115) is never emitted -- `term_to_binary`'s
  flags omit `DFLAG_SMALL_ATOM_TAGS`.

- **Encode options (`minor_version`).** `encode_with_prefix` /
  `encode_term` default to OTP's `minor_version` 2. The
  `_with_opts` variants take an `EncodeOpts { minor_version }`
  (`MinorVersion::{V0, V1, V2}`) and mirror
  `erlang:term_to_binary/2`'s `{minor_version, 0 | 1 | 2}`: mv0
  clears both `DFLAG_NEW_FLOATS` and `DFLAG_UTF8_ATOMS` (legacy
  `FLOAT_EXT` floats + latin-1 atoms); mv1 clears only
  `DFLAG_UTF8_ATOMS` (modern floats, latin-1 atoms); mv2 is the full
  modern shape. Only atom and float tag selection changes; every
  other tag is version-invariant. Verified byte-for-byte against
  OTP via `tests/encode_minor_version.rs`.
- **Tuples.** `SMALL_TUPLE_EXT` (104), `LARGE_TUPLE_EXT` (105).
  `Term::Tuple(Vec<Term>)`. Encoder picks tag based on arity.
- **Lists.** `LIST_EXT` (108) with explicit tail (proper or
  improper), `NIL_EXT` (106) for `[]`, `STRING_EXT` (107) for
  byte-list optimisation. `STRING_EXT` decodes to
  `Term::List` of `Term::SmallInteger` for non-empty payloads, and
  to `Term::Nil` for the empty case (matching OTP's early-exit in
  `external.c`), so round-trip with `binary_to_term/1` is
  content-equal. Encoder follows OTP's heuristic: if every element
  is an integer in `0..=255` and the length fits in `u16`, emit
  `STRING_EXT`; otherwise `LIST_EXT`. A list may also be written as
  a chain of `LIST_EXT` segments (each tail its own segment): the
  chain ends in `NIL_EXT` or `STRING_EXT` for a proper list, or in
  any other tail term for an improper one, and
  `binary_to_term/1` reads the chain as the one list it spells; the
  decoder does the same, so a
  decoded `Term::List` is never empty and its tail is never a
  `Term::List`.
- **Binaries.** `BINARY_EXT` (109), `BIT_BINARY_EXT` (77) with the
  trailing `Bits` byte. `Term::Binary(Vec<u8>)` for whole-byte
  binaries, `Term::BitBinary(BitBinary)` for the bit-shaped form.
  `BitBinary::new(bytes, bits_in_last_byte)` enforces OTP's
  bit-count rule: `bits_in_last_byte` must be in `1..=8` for
  non-empty bytes, or `0` only for the empty bitstring (`<<>>`).
  `BitBinary::default()` is that empty bitstring; it exists so
  `into_bit_binary` can move an owned `BitBinary` out of a `Term`
  with `std::mem::take`.
- **Maps.** `MAP_EXT` (116). `Term::Map(Vec<(Term, Term)>)`. Order-
  preserving; OTP rejects duplicate keys at decode time and so do
  we. Encoder preserves insertion order; the OTP guarantee about
  duplicate-key rejection is mirrored.
- **Native records.** `RECORD_EXT` (67), introduced in OTP 29.
  `Term::NativeRecord` carries module atom, record-name atom,
  exported marker, and field name/value pairs in the wire order
  emitted by OTP. Decoder accepts only flags `0` and `1`; reserved
  flag bits fail as `DecodeError::InvalidRecordFlags`. Construct
  values with `Term::native_record(NativeRecord { ... })`; the
  helper keeps the variant's compact boxed storage out of calling
  code.
- **Identity terms.** `Term::Pid(erly_symbols::Pid)`,
  `Term::Port(erly_symbols::Port)`, `Term::Reference(erly_symbols::Ref)`.
  Decoder widens legacy encodings (`PID_EXT` 103, `NEW_PORT_EXT`
  89, `REFERENCE_EXT` 101, `NEW_REFERENCE_EXT` 114) to canonical
  OTP-26 shapes before constructing. Encoder always emits
  `NEW_PID_EXT` (88), `V4_PORT_EXT` (120), `NEWER_REFERENCE_EXT`
  (90). The legacy reference forms require their first ID word
  to fit OTP's 18-bit range; `NEWER_REFERENCE_EXT` retains its
  separate modern wire contract.
- **Functions and exports.** `NEW_FUN_EXT` (112) with module, free
  variables, arity, uniq, index, oldindex, oldunique, pid.
  `num_free` is derived from `free_vars.len()` at encode time;
  there is no separate `num_free` field on the `NewFun` struct.
  Decode rejects `num_free > 255`, matching OTP's `MAX_ARG`
  validation before allocating the environment.
  `EXPORT_EXT` (113) for `fun M:F/A` references, with arity as a
  `u8`. Decode rejects an arity above 255, which is intentionally
  stricter than OTP: `external.c:5004-5010` validates only
  `is_small` and `arity >= 0`, and the sole `MAX_ARG` bound in the
  decode path (`external.c:6361`) applies to `NEW_FUN_EXT`'s
  `num_free`. 255 is the real BEAM arity limit, so a wider value
  describes no callable function; see `docs/by-design.md`. Both as
  typed variants on `Term`. Construct compiled funs with
  `Term::new_fun(NewFun { ... })`; the helper owns the compact
  boxed storage. Removed `FUN_EXT` (117) is rejected on decode
  with a typed error (not seen in OTP 24+ output).
- **Compressed wrapper.** Tag 80, zlib-deflated body. As in OTP,
  this wrapper is valid only directly after the standalone version
  byte; nested wrappers and the no-version decode entry points reject
  it. Decoder inflates through a `declared_size + 1` read bound before
  checking the exact declared size, so a false small declaration cannot
  drive unbounded output growth. The output buffer grows in small,
  explicitly bounded steps as zlib produces bytes; the declaration is
  not trusted as an up-front allocation request. Erly caps the declared
  payload at 32 MiB as a format-layer resource policy. That cap is
  intentionally stricter than OTP, which can take a slower sizing path
  for larger declarations. Encoder emits only uncompressed forms in
  v0.1; a compressed-encode opt-in is deferred (see Out of scope).

One format-identification entry point:

- `probe(&[u8]) -> bool` -- returns `true` if `bytes[0] == 0x83` and
  `bytes[1]` is in the ETF tag range (67, 70..=121). Loosest ETF-family
  probe per ADR 0018: no outermost-term-shape inspection; cannot
  distinguish raw ETF from cprof / msacc / boot-script bytes. Useful
  only when the caller wants "is this any ETF blob?" and has already
  run the more-specific family probes. Never panics.

Two decode entry points:

- `decode_with_prefix(&[u8]) -> Result<Term, DecodeError>` --
  validates the leading `131` version byte and decodes one term.
  This is the standalone form that `term_to_binary/1` produces and
  the only entry point that accepts the outer `COMPRESSED` wrapper.
- `decode_term(&[u8]) -> Result<(Term, &[u8]), DecodeError>` --
  decodes one term with no prefix check, returns the tail. Used by
  the distribution layer when the version byte is implied by the
  distribution header.

Two encode entry points mirroring decode:

- `encode_with_prefix(&Term) -> Vec<u8>` -- prepends `131`.
- `encode_term(&Term, &mut Vec<u8>)` -- appends without prefix; used
  by chained encoders and the distribution layer.

Portable hashing entry points live under `portable_hash`:

- `make_hash2(&Term) -> Result<HashOutcome, HashError>` returns OTP's
  full 32-bit core plus the number of nodes visited.
- `phash2(&Term)` and `phash2_range(&Term, Range)` apply the
  `erlang:phash2/1,2` result rules.
- `make_hash(&Term)` and `phash_range(&Term, Range)` expose the
  distinct legacy algorithm behind `erlang:phash/2`.

These functions borrow the ETF graph; they do not encode it or clone it.
The constants and traversal live in `erly-term-hash`, while this crate
supplies only the structural adapter. Empty and single-field native records
hash exactly. A multi-field native record returns
`HashError::NonPortableNativeRecordOrder`: OTP walks its values in a
VM-local atom-table-index order that `RECORD_EXT` does not carry. Legacy
`phash` returns `HashError::LegacyNativeRecord` for native records rather
than inventing a value.

The `DecodeError` enum surfaces specific failure modes: unknown tag,
truncated input, invalid UTF-8 in atom, invalid float, non-finite
float (NaN or Infinity), atom-cache reference encountered (see Out
of scope), removed `FUN_EXT` encountered, duplicate map key, invalid
big-integer sign byte, zlib decompression failure, compressed size
exceeding erly's 32 MiB cap, misplaced compressed wrapper,
`NEW_FUN_EXT` free-variable overflow, invalid legacy reference ID,
and so on. No `panic!` on user input.

`Term` owns compound children structurally. Its `Drop`, `Clone`, `Eq`,
`Hash`, and `Debug` implementations use explicit work stacks, so manually
built terms remain safe at arbitrary input depths without consuming the Rust
call stack. Traversal continuation state scales with nesting depth, not sibling
count; destruction retains each compound node's original child allocation
instead of copying a wide node into a second work buffer. Cloning copies the
compound structure into the eventual output containers, while atoms and
identity values retain their shared backing where applicable. Debug streams
the established compact enum representation directly to the formatter.
Alternate Debug (`{:#?}`) intentionally remains compact: pretty indentation is
diagnostic presentation, not a stable text contract, and would reintroduce
recursive formatter state when a `Term` is embedded inside another derived
value.

The decoder materializes compound terms with an explicit build-frame
stack as well. Tuple elements, list elements and tail, map keys and
values, native-record values, and new-fun environment values are read in
wire order without recursive Rust calls. There is no nesting-depth ceiling.
Map duplicate-key detection hashes each owned key and retains indices into the
eventual pair vector instead of cloning key subtrees into a temporary set;
hash collisions still use exact term equality before reporting a duplicate.
An outer compressed wrapper is inflated under the 32 MiB declared-size
policy. Inflation capacity follows produced output instead of the
untrusted size declaration. The result is decoded with a fresh inner
decoder, so distribution atom-table state does not leak into standalone
compressed input. As in OTP, unread bytes after the first term in the
inflated buffer are accepted.

The ordinary encoder uses an explicit continuation stack too. Tuple
elements, list elements and tail, map keys and values, native-record
values, and new-fun environment values retain their established wire
order without recursive Rust calls. A single frame stays inline and the
parent stack is allocated only when nesting requires it; leaf and flat
compound terms take a direct path. Encoding deeply nested manually built
terms is therefore stack-safe without allocating continuation stacks for
the common shallow shapes.

The ordinary encoder remains infallible and does not observe atoms through a
callback. Fallible atom admission belongs to the VM-to-ETF conversion that
has the relevant VM policy; atom-cache substitution belongs to the
distribution encoder that owns connection state. The traversal above keeps
their required wire order, but this crate does not add a callback or error
surface solely to anticipate those consumers.

Two cross-cutting helpers live alongside the codec because every
caller of `Term` needs them and duplicating each across N crates
introduced silent divergence (some local copies mis-described
`BigInt` as `Integer(0)` in error messages):

- `TermDescription` -- a small diagnostic enum that names the
  shape of a `Term` without cloning its sub-trees. Used in error
  messages by every codec crate that surfaces "I got this unexpected
  shape." Variants cover `Atom(String)`, `Integer(i64)`,
  `Tuple(usize)`, `List { length }`, `Pid`, `Port`, `Map { entries }`,
  `NativeRecord { fields }`, `Binary { bytes }`,
  `BitBinary { bytes, bits_in_last_byte }`, and `OtherShape` (the
  catch-all for `BigInt`, `Float`, `Reference`, `Export`, `NewFun`).
  `Term::Nil` maps to `List { length: 0 }`, not `OtherShape`. The
  two pre-consolidation local copies stay local because their
  decoders need finer discrimination than this set, and they draw
  the lines differently: `erly-erl-ast` splits out `Float`, `Nil`,
  `Reference`, `Export`, and `NewFun`; `erly-cluster` splits out
  `Float`, `Nil`, `Reference`, `BigInt`, `BitBinary`, and a single
  `Fun` covering both fun shapes. New codec crates re-export this
  type rather than adding a third dialect.
- `describe_term(&Term) -> TermDescription` -- the canonical
  conversion. Maps `BigInt` to `OtherShape` (never to `Integer(0)`,
  which actively lies in error messages), and `BitBinary` to its own
  variant rather than to `Binary` (a bare byte count would hide the
  bit alignment: a nine-bit value occupies two bytes, so `binary(2)`
  would suggest a sixteen-bit payload). `BitBinary` renders its bit
  total -- a nine-bit value is `bitbinary(9b)` -- for the same
  reason: `bitbinary(2+1b)` reads naturally as two bytes *plus* one
  bit, which overstates it exactly the way `binary(2)` did.
- `term_to_u64(&Term) -> Option<u64>` -- non-negative integer
  extraction across all three integer wire shapes:
  `SmallInteger(u8)` (always non-negative), `Integer(i32)` (rejects
  negatives via `u64::try_from`), and `BigInt` (rejects negative
  sign; rejects digit lists wider than 8 bytes; little-endian
  accumulation otherwise). Returns `None` for any non-integer
  variant. Decoders that need a typed error wrap the `None` at
  the call site.
- `bigint_to_u64(&BigInt) -> Option<u64>` -- the `BigInt` arm of
  `term_to_u64`, exposed on its own for decoders that have already
  matched the variant and want to attach a typed error to the
  `None`. Rejects a negative sign byte and digit lists wider than
  eight bytes; accumulates little-endian base-256 otherwise. The
  sign check lives here rather than at the call site so a caller
  that forgets to guard `Sign::Negative` gets `None` rather than a
  positive `u64` reconstructed from a negative value's digits.
- `term_to_i64(&Term) -> Option<i64>` -- signed integer extraction.
  Covers the same three wire shapes as `term_to_u64` but accepts
  negative `Integer(i32)` values and negative `BigInt`s (sign byte
  1, digit list at most 8 bytes). Returns `None` for any non-integer
  variant. Use when the protocol field is signed.
- `etf_map_get_atom_strict(&[(Term, Term)], &str) -> Result<Option<Atom>, TermDescription>`
  -- atom-keyed map lookup that distinguishes the three relevant
  cases: `Ok(None)` for key absent, `Ok(Some(atom))` for key
  present with an atom value, and `Err(describe_term(v))` for
  key present with a non-atom value. Used by live-node BIF
  decoders that need to surface `Field is wrong type` as a
  typed `DecodeX` error rather than collapsing it to
  `MissingKey`. Plain "key absent or wrong type both return
  None" lookups should stay local to the caller; the strict
  helper exists for callers where the absent-vs-wrong-type
  distinction is load-bearing.

Seven shape-asserting decode helpers consolidate the pattern that was
previously duplicated across every live-node BIF-codec crate. Each
returns `Result<T, TermDescription>` -- error-type-agnostic so call
sites `.map_err` to their own error type. Helpers:

- `expect_atom(&Term) -> Result<Atom, TermDescription>` -- clones the
  atom or returns the actual shape.
- `expect_bool(&Term) -> Result<bool, TermDescription>` -- accepts the
  atoms `true` and `false` only; any other atom or non-atom returns the
  actual shape.
- `expect_nonneg_integer(&Term) -> Result<u64, TermDescription>` --
  delegates to `term_to_u64`; surfaces `None` as a shape error.
- `expect_list_ref(&Term) -> Result<&[Term], TermDescription>` --
  accepts `Nil` (empty) and `List`; returns a slice of elements.
- `expect_tuple_ref(&Term, usize) -> Result<&[Term], TermDescription>`
  -- accepts a `Tuple` of the given arity; returns a slice of elements.
- `expect_pid(&Term) -> Result<Pid, TermDescription>` -- clones the pid
  or returns the actual shape.
- `decode_string(&Term) -> Result<String, TermDescription>` -- decodes
  a string from a `Binary`, a charlist (`List` of codepoint integers),
  or `Nil` (empty). Binary arm uses strict `String::from_utf8`;
  invalid UTF-8 bytes surface as `Err(TermDescription)` rather than
  being silently replaced with U+FFFD. Charlist arm validates each
  element strictly: non-integer element or out-of-range codepoint
  surfaces as a shape error rather than silently truncating.
  This is the canonical string decoder for BIF replies; `Nil` as the
  empty charlist is explicitly handled.

### Owned-payload decode helpers

The `into_*` family is the consuming counterpart to `expect_*`: same
`Result<T, TermDescription>` return and the same `.map_err(|got| ...)`
call-site idiom, but the payload is moved out of the term rather than
copied out of a borrow. Callers that already own the `Term` should
reach for these; the `expect_*` form then costs a full copy of the
payload.

`Term`'s manual `Drop` impl (the iterative destructor) makes
`match owned { Term::Binary(b) => b }` an E0509 error. Field-level
`std::mem::take` through `&mut` is the escape and copies nothing; each
helper does that internally and consumes the `Term` at the seam, so no
caller is left holding a hollowed-out husk. On mismatch the
`TermDescription` is built before anything is moved, so the diagnostic
`resilience.md` requires survives the optimisation.

- `into_binary(Term) -> Result<Vec<u8>, TermDescription>` -- takes the
  byte buffer out of a `Binary`.
- `into_bit_binary(Term) -> Result<BitBinary, TermDescription>` -- takes
  the `BitBinary` out of a `BitBinary` term. `BitBinary::default()` is
  the empty bitstring `<<>>`, which is what makes the take legal.
- `into_tuple(Term, usize) -> Result<Vec<Term>, TermDescription>` --
  owned counterpart to `expect_tuple_ref`; same arity check.
- `into_list(Term) -> Result<Vec<Term>, TermDescription>` -- owned
  counterpart to `expect_list_ref`; same `Nil`-is-empty and
  improper-list-is-a-mismatch rules.
- `into_map(Term) -> Result<Vec<(Term, Term)>, TermDescription>` --
  takes the key-value pairs out of a `Map`, in insertion order.
- `into_string(Term) -> Result<String, TermDescription>` -- owned
  counterpart to `decode_string`, accepting the same three shapes with
  the same strict validation. The `Binary` arm reuses the term's byte
  buffer as the `String`'s storage; the charlist arm builds a fresh
  `String` either way and delegates to `decode_string`.

Coverage stops at variants whose payload is an owned heap container.
There is deliberately no `into_atom` / `into_pid` / `into_bool` /
`into_nonneg_integer`: `Atom` is an `Arc<str>` and `Pid` is
`{ Atom, u32, u32, u32 }`, so `expect_atom` / `expect_pid` cost one
relaxed refcount bump with nothing to reclaim, and an owned variant
would relocate the bump rather than remove it while forking the
canonical helper set every crate is told to import.

### Erlang source rendering

- `push_float_literal(&mut String, EtfFloat)` -- appends `EtfFloat` to
  the buffer as an Erlang source float literal. The single canonical
  renderer for every pretty-printer in the workspace that emits a float
  (`erly-appup`, `erly-relup`, `erly-app-resource`, `erly-erl-ast`),
  in the same spirit as `erly_symbols::push_atom_name` for atom quoting
  (ADR 0004). ETF is a binary format, so this is the crate's one piece
  of source syntax; it lives here because the rule leans on the
  finiteness invariant only `EtfFloat` carries, and taking `EtfFloat`
  rather than `f64` makes that invariant the caller's problem at
  construction rather than the renderer's at print time.
  The rule is `Display` plus a `.0` suffix when `Display` emitted no
  decimal point. `Display` alone drops the fraction of an integer-valued
  float (`1.0` -> `1`), and Erlang scans that back as an integer:
  `erl_scan:string("1.")` is `{ok, [{integer, 1, 1}, {dot, 1}], 1}` on
  OTP 29. `Debug` alone keeps the point but reaches for exponent
  notation at the extremes, and Erlang rejects an exponent with no
  decimal point: `erl_scan:string("1e16.")` is
  `{error, {1, erl_scan, {illegal, integer}}}`. Rust's `Display` for
  `f64` never emits exponent notation at any magnitude, so testing for
  `'.'` alone is sufficient and an `'e'` arm would be dead code.

### Term ordering

- `compare_terms(&Term, &Term) -> core::cmp::Ordering` and
  `compare_terms_exact(&Term, &Term) -> core::cmp::Ordering` -- the
  canonical Erlang standard term order (the order used by `erlang:'<'/2`,
  `lists:sort/1`, and `ordered_set` ETS / Mnesia tables) and its exact-mode
  map-key counterpart (where an integer sorts before a float of equal value).
  This is the workspace comparator: callers needing Erlang-order sorting
  (`erly-io-lib`'s `~k` map printing --- `~K`, the custom-ordering-fun
  form, is out of scope there and is not backed by this comparator;
  `erly-mnesia`'s `ordered_set` key order) call it rather than
  re-deriving the rules.
  Deliberately a free function, not `impl Ord for Term`: `Term` carries
  an `f64`, so committing `Term: Ord` is a pre-1.0 public-API decision
  (ADR 0007) reserved for the 1.0 review; the free function gives the
  order without freezing a blanket `Ord` whose NaN / int-float-equality
  semantics would surprise a general `Ord` caller. Cross-type order
  (ascending): `number < atom < reference < fun < port < pid < tuple <
  record < map < nil < list < bitstring`, matching OTP
  `erts/emulator/beam/utils.c` `erts_cmp_compound` and the `*_DEF`
  constants in `erl_term.h`. Within-type: numbers by value across
  integer/float types (an integer and a float of equal value compare
  `Equal` in standard order, matching OTP's non-exact `erts_float_comp`;
  bignums compared exactly, no precision loss); atoms by code-point
  name; tuples by arity then elements; lists head-then-tail with a
  shorter proper prefix less; maps by size, then keys in *exact* term
  order (an integer key sorts before a float key of equal value), then
  values; bitstrings bit-by-bit then bit-length. Pid / Port / Reference
  / fun / native-record ordering is implemented structurally from the
  `utils.c` field order (total, never panics) but is not source-
  expressible and so is unit-tested rather than oracle-verified. See
  the module docs in `src/order.rs` for the exact-mode mechanism and
  the oracle in `tests/order_oracle.rs`.
  - **Atom-keyed map ordering follows atom *name* order.** Map keys
    are compared in standard term order, so atom keys sort by name
    (code-point order). A live BEAM node orders a *flatmap*'s atom
    keys by the atom *table index* --- a runtime value not recoverable
    from the term alone. For a map whose atom keys' index order differs
    from their name order, `compare_terms` disagrees with a running
    node on the internal key order. Name order is the only stable,
    reproducible choice for a table-less comparator, so it is
    deliberate; it is also precisely why this corner is outside the
    differential oracle's coverage (the atom index is not expressible
    in Erlang source).

## Out of scope

### Out of domain

- **Distribution atom-cache references.** `ATOM_CACHE_REF` (tag 82)
  requires connection state (the per-connection atom cache table)
  and does not fit a stateless decoder. The decoder rejects it with
  `DecodeError::AtomCacheRef` and the distribution crate
  (`erly-erldist`) wraps `erly-etf` with a cache-resolving layer
  that translates 82s to `Atom`s before the bytes reach this crate.
- **`LOCAL_EXT`** (tag 121, OTP 26). Opaque local-only encoding;
  the spec explicitly says only the matching local decoder can read
  it. Decoder rejects with `DecodeError::LocalExt`. Out of scope to
  produce or consume.
- **`FUN_EXT`** (tag 117, removed). Decoder rejects with a typed
  error. Reading bytes from pre-OTP-23 systems is not on the
  supported range.
- **DoS hardening.** Per stewardship trust model, this crate trusts
  user-supplied bytes from the user's own toolchain. Iterative
  materialization prevents Rust call-stack overflow without imposing a
  nesting ceiling. Independent correctness/resource bounds remain on
  declared compressed output, large-big digit bytes, and format-defined
  counts. We do not harden against attacker-tuned inputs.
- **Salsa and async.** Per ADRs 0002 and 0003, a `erly-etf-salsa`
  adapter crate has clear shape and purpose (sync/salsa wrapper
  around this sans-io foundation) and is governed by the scope-doc
  process (ADR 0005), not caller demand. This crate stays sans-io
  and `Send + Sync + 'static`.
- **Logging.** Foundation crates return data; they do not log.
- **Big-integer arithmetic.** `BigInt` here is a wire-format value,
  not a number. A `num-bigint` adapter is the right home; not in
  v0.1.

### Deferred (with engineering reason)

- **Compressed-encode opt-in.** Emitting `term_to_binary(_, [compressed])`
  equivalent output is in-domain. Deferred from v0.1 because the
  representative-workload benchmark needed to pick a compression
  level (and to validate that the encode-then-compress path beats
  the raw-encode path on realistic terms) has not been authored;
  shipping a level-selection API without measurement would commit
  to a default that may not match real caller terms.
- **Fuzz target.** A `cargo-fuzz` (or `proptest`-backed) target
  seeded with the committed oracle bytes plus the real-fixture Dbgi
  blob is in-domain for any format crate. Deferred from v0.1 because
  the fuzz harness and corpus infrastructure are not yet in the
  workspace; the oracle, round-trip property tests, and decode unit
  tests already exercise every in-scope tag.
- **Bulk-binary decode benchmark.** The 200 MB/s budget for
  bulk-binary workloads is not yet measured -- the criterion suite
  uses a 1 MB list of `{ok, 42}` which is atom-heavy and pays
  per-element allocation. Engineering reason: a binary-blob workload
  fixture (real Dbgi or synthetic 1 MB BINARY_EXT) is not yet
  captured; existing measurements describe atom-heavy workloads
  honestly.

## Definition of done for v0.1

- The `Term` enum, the two decode entry points, the two encode entry
  points, the `DecodeError` enum, plus the diagnostic / integer-
  extraction helpers (`TermDescription`, `describe_term`,
  `term_to_u64`) implemented per the surface above. No `panic!` on
  user input; no `unwrap` outside tests.
- Re-exports: `Atom`, `Pid`, `Port`, `Ref` (from `erly-symbols`, the
  identity types `Term`'s own variants carry); `HashError`,
  `HashOutcome` (from `erly-term-hash`, returned by
  `portable_hash::make_hash2`). Canonical definitions stay in the
  defining crates; these exist so a consumer can name what `erly-etf`
  hands it without taking a second dependency.
- Round-trip property test: arbitrary `Term` -> encode -> decode
  -> equals original, for every variant in scope. Variant-local
  generators in proptest, composed at the top level.
- Differential oracle (per ADR 0008) at
  `crates/erly-etf/tests/fixtures/etf_oracle.toml`. Generated by
  `cargo xtask gen-etf-oracle` driving `oracles/etf/probe.erl` over
  curated inputs. Each entry pins (term-as-Erlang-source, encoded-
  bytes-hex). Test asserts: our decoder on the bytes produces a
  Term that re-encodes identically; our encoder of the equivalent
  Term in Rust produces the same bytes.
- Real-fixture test: a Dbgi blob extracted from a committed BEAM,
  decoded by us, structure verified against a small expected
  shape. Confirms we handle a real-world payload.
- Performance budget met for the workloads it covers (small
  terms and 1 KB records; see Performance budget below). The
  bulk-binary 200 MB/s line is deferred; see Out of scope.
- Scope-doc Status set to `ready`.

## Performance budget

- Workload: hot in two callers. (1) BEAM chunk reader: Dbgi
  blobs are ETF-encoded compiled forms, often a few KB to a few
  hundred KB. (2) Distribution layer: small terms (PID, atom,
  tuple) decoded at message rate, plus large terms in payloads.
- Budget:
  - Decode of a small term (Pid, single atom, small tuple):
    O(100 ns), bounded by allocation and atom interning.
  - Decode of a 1 KB record: under 1 microsecond. Encode within
    a small factor of decode.
  - Bulk-binary decode (a Dbgi-style blob with few atoms,
    mostly tuple/list/binary terms): >= 200 MB/s sustained on
    commodity x86_64. Atom-heavy small-term lists pay an
    allocate-per-element cost and are bounded separately by
    that allocation throughput, not the bulk-binary line.
    This workload is unmeasured pending a binary-blob fixture
    (see Out of scope).
  - Allocation: one per-term `Vec` for compound terms (tuple, list,
    map, binary). Reference ID words decode in a fixed five-word stack
    buffer. Numeric ordering uses borrowed or inline magnitude views and
    virtual bit shifts rather than allocating temporary normalization
    buffers. Legacy float encoding formats through its fixed wire-field buffer
    without temporary strings. Encoder and decoder continuation frames remain
    inline for common nesting depths and spill to the heap only for deeper
    terms. List ordering walks compact segments and list-valued tails with
    borrowed cursors rather than cloning suffixes. Map ordering uses iterative
    bottom-up merge continuations, retaining `O(n log n)` key sorting. Indices
    and merge scratch use fixed storage through OTP's flatmap limit; larger
    maps share one heap allocation. Atoms use the 24-byte `erly-symbols`
    representation (inline up to 22 UTF-8 bytes, borrowed `'static` literals,
    or shared `Arc<str>` for longer dynamic atoms), and legacy atom transcoding validates and
    emits Latin-1 in one character pass with header backpatching. String
    extraction validates borrowed binary bytes before allocating its owned
    `String`, so malformed UTF-8 has no discarded payload allocation. Rare
    native-record and compiled-fun payloads are boxed so their fields do not
    inflate every `Term`; the 64-bit layout is pinned at 64 bytes (one cache line).
  - Deep compound ordering uses an explicit heap worklist, including
    map-key sorting continuations, so native stack use does not grow
    with term depth.
- Benchmarks: Criterion target in `crates/erly-etf/benches/etf.rs`,
  three input sizes (small term, 1 KB, 1 MB) for both decode and
  encode, a maximum-size 64 KB `STRING_EXT` decode workload, plus an
  encode-only leaf term that guards the direct path against
  continuation-machinery overhead, plus an `owned_extraction` group
  comparing the `into_*` family against the `expect_*`-plus-clone shape
  it replaces.

Last measured on x86_64 (Linux 7.0.3-arch1-1, Rust 1.92.0, OTP 28):

| Workload          | Encode time  | Encode thrpt  | Decode time  | Decode thrpt |
| ----------------- | ------------ | ------------- | ------------ | ------------ |
| small ({ok, 42})  | ~21 ns       | ~413 MiB/s    | ~49 ns       | ~176 MiB/s   |
| 1 KB (record)     | ~205 ns      | ~1.1 GiB/s    | ~603 ns      | ~375 MiB/s   |
| 1 MB (list-of-small-terms) | ~1.1 ms | ~775 MiB/s | ~10.6 ms  | ~80 MiB/s    |

Note on the 1 MB workload: the benchmark is a list of ~111,000 copies
of `{ok, 42}`, so decode cost is dominated by per-element allocation
and `Arc<str>` cloning for the `ok` atom. The scope doc's 200 MB/s
target was intended for bulk-binary workloads (Dbgi chunks); the per-
element overhead of atom-interned terms is the correct accounting for
this shape. The 1 KB and small-term numbers meet the budget
comfortably. Bulk binary-blob decode throughput would be significantly
higher since it skips atom allocation entirely.

### Owned-payload extraction comparison

The `into_*` family measured against the `expect_*`-plus-clone shape it
replaces, on an Intel Core Ultra 9 285HX host (Linux 7.1.3), Criterion's
optimized benchmark profile, 100 samples, setup excluded from the timing
via `iter_batched`:

| Workload | `expect_*` + clone | `into_*` |
| -------- | ------------------ | -------- |
| 1 MiB `Term::Binary` | 15.871 µs | 49.213 ns |
| 64k-element `Term::List` | 1.5069 ms | 177.96 ns |

Both `into_*` medians are the constant-time cost of moving a `Vec`
header, so they do not scale with payload size while the clone arms do.
The list gap is the wider one because cloning a list copies every
element `Term` through the crate's continuation machinery, not just a
byte buffer. These are adjacent comparison medians on one host, not a
cross-platform performance contract; they are recorded because the
difference is orders of magnitude clear of the ~5% run-to-run noise this
workspace shows on identical binaries.

### Stack-safe encoder comparison

The iterative encoder was compared immediately after the recursive baseline
on an otherwise quiet Intel Core Ultra 9 285HX host (Linux 7.1.3, Rust
1.94.0). Both runs used Criterion 0.5.1's optimized benchmark profile, a
three-second warmup, 100 samples, and an approximately five-second target per
workload. The recursive run completed before the iterative run began, and
each used a separate on-disk Cargo target. Criterion extended the iterative
1 MB measurement to approximately 8.3 seconds to retain all 100 samples.

| Encode workload | Recursive median | Iterative median | Change |
| --------------- | ---------------- | ---------------- | ------ |
| leaf (`42`) | 11.810 ns | 11.007 ns | -6.80% |
| small (`{ok, 42}`) | 21.456 ns | 19.098 ns | -10.99% |
| 1 KB record | 168.672 ns | 158.836 ns | -5.83% |
| 1 MB list of `{ok, 42}` tuples | 2.364 ms | 1.606 ms | -32.09% |

These are adjacent comparison medians, not a new cross-platform performance
contract. They show that removing recursive traversal did not trade stack
safety for slower ordinary encoding on the covered workloads.

## Test strategy

- **Real fixtures.** Dbgi blob extracted from
  `crates/erly-symbols/tests/fixtures/test_simple.beam` (OTP 27
  output, compressed ETF). Test in `tests/decode_realfixture.rs`
  decodes it and verifies top-level structure.
- **Decode unit tests.** `tests/decode_unit.rs` covers every
  in-scope tag with hand-constructed canonical bytes, plus all
  reject cases (AtomCacheRef, LocalExt, RemovedFunExt, truncated
  inputs, bad version byte, non-finite floats, noncanonical nonzero
  bigint sign-byte handling,
  compressed placement/size/truncation/over-inflation, empty bitstring,
  `NEW_FUN_EXT` free-variable bounds, and legacy/modern reference-word
  boundaries). Valid, malformed, mixed-container, late-sibling, and
  atom-cache-resolution cases decode 50,000 levels deep on a 128 KiB
  thread stack;
  ordering cases pin list-element-before-tail, map-key-before-value
  and duplicate-before-value precedence, record names before values,
  and export/new-fun/identity atom positions.
- **Round-trip property tests.** `tests/roundtrip.rs`. Per-variant
  proptest generators (leaves + bounded recursive compound terms,
  depth <= 3). Top-level invariant: encode -> decode == original
  for every variant including Pid, Port, Ref, NewFun, BigInt
  (including zero-digit), floating-point, empty bitstring, and
  Term::Integer across the full i32 range including 0..=255.
  256 cases per suite.
- **Deep-term value-trait tests.** `tests/term_stack_safety.rs` builds
  manually nested terms that alternate tuple, list, map, native-record,
  and new-fun nodes. It exercises destruction on a 64 KiB thread stack
  and clone/equality/hash/Debug on a 128 KiB thread stack, pins the 64-bit
  `Term` layout, compares iterative hashing with the previous derived field
  order, and pins compact Debug output across every variant. Formatter failure
  and alternate-compact behavior are covered explicitly.
- **Deep-term encode tests.** `tests/encode_stack_safety.rs` pins exact
  shallow bytes and list-form selection, nested `NEW_FUN_EXT` size
  patching, 50,000 unary tuples, and 20,000 mixed tuple/list/map/record/fun
  frames. Deep cases run on a 128 KiB thread stack.
- **Wide-term continuation tests.** Unit coverage constructs a
  10,000-element tuple, verifies destruction keeps the original child
  allocation, and records that clone, equality, hashing, Debug, and
  destruction retain one parent continuation instead of one task per sibling.
- **Differential oracle (ADR 0008).** `tests/etf_oracle.rs`. A
  curated set of Erlang source terms run through OTP 29's
  `term_to_binary/1` via `cargo xtask gen-etf-oracle`; oracle
  committed at `tests/fixtures/etf_oracle.toml`. Test asserts:
  decode oracle bytes -> re-encode == oracle bytes, byte-for-byte.
  The corpus retains a 1,023-level unary tuple as deep historical
  coverage; decoder acceptance is no longer capped at that depth.
  Native records use OTP's `records:create/4` expression path in the
  oracle inputs. Pid/Port/Ref/NewFun/Compressed omitted from oracle
  (runtime state or non-expressible in stable source;
  covered by decode unit tests and round-trip property tests).
- **Term-order oracle (ADR 0008).** `tests/order_oracle.rs`. A
  curated set of Erlang term *pairs* run through OTP's standard term
  order (`<` / `>`) via `cargo xtask gen-etf-term-order-oracle`
  driving `oracles/etf-term-order/probe.erl`; oracle committed at
  `tests/fixtures/etf_term_order_oracle.toml`. Each entry pins
  `(left-source, right-source, lt|eq|gt)`. The test reconstructs the
  equivalent `Term` values in Rust and asserts `compare_terms` agrees
  with OTP, plus antisymmetry. Covers every cross-type boundary and
  the subtle within-type cases (int/float equal value, bignum vs
  float, tuple arity, proper vs improper lists, nil-vs-cons, map size
  / key / value order, exact-mode map keys, binary bit-length tails).
  Pid/Port/Ref/fun/native-record pairs are omitted (not source-
  expressible; covered by `src/order.rs` unit tests). The oracle test
  skips cleanly when the fixture is absent (regenerated serially by
  the orchestrator's single BEAM-backed `gen-*-oracle` run).
- **Fuzz target.** Deferred; see Out of scope.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static` `Term`
values. Std-only at the public surface plus `flate2` for the
compressed-term wrapper. `flate2` is a default dependency (no
feature flag) since real Dbgi blobs land compressed; a future
`no-flate2` feature for size-constrained callers can be added
when one materialises.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and pulls in the matching feature on
`erly-symbols`. Types with construction invariants use manual
`Deserialize` impls so their validating constructors run during
deserialization: `EtfFloat` deserializes via `EtfFloat::try_from`
to preserve the finite-only invariant (NaN and Infinity are
rejected); `BitBinary` deserializes via a `BitBinaryParts` shadow
struct through `BitBinary::new` to enforce the `bits_in_last_byte`
range rule. All other types (`Term`, `Sign`, `BigInt`, `Export`,
`NewFun`) direct-derive -- their only invariant is structural shape.
`DecodeError`, `NonFiniteFloatError`, and `InvalidBitCountError` are
intentionally **not** serde-derived -- errors are produced at the
call site, not persisted.

## Open questions

1. **Structural-atom substitution inside Pid / Port / Reference /
   NewFun / Export.** Atom-cache substitutes atoms in `Tuple` /
   `List` / `Map`, not in structured positions (node atom, module,
   function). OTP substitutes these; we exclude them in
   `collect_atoms` since the encoder cannot substitute them yet.
   Full parity requires threading an atom-encoding hook through
   `erly_etf::encode_term` so that the cache-aware caller can
   intercept identity-type atom slots during encode. That hook
   design sits at the `erly-erldist` boundary (where the per-
   connection atom cache lives), not here. Deferred to the
   `erly-erldist` atom-cache encoder chunk; unblocking work
   is owned by that crate, not by erly-etf.

## Notes on design choices

Three load-bearing decisions, surfaced briefly because the
alternatives are tempting:

- **One `Term` enum with everything.** Splitting `Term` into
  `WireTerm` and `LogicalTerm` (e.g. for atom-cache resolution)
  would push complexity into every caller. Instead, the cache-
  resolution boundary is at the byte level: the dist crate hands
  resolved bytes to `erly-etf`, which sees only fully-formed
  terms.
- **Wire-shape canonicalisation at decode.** Legacy tags
  (`PID_EXT`, `ATOM_EXT`, `NEW_REFERENCE_EXT`) are widened during
  decode so callers receive canonical OTP-26+ shapes. Encoder
  always emits canonical shapes. Callers never branch on
  encoding age; the format crate owns that complexity.
- **`ATOM_CACHE_REF` as a hard error, not silent passthrough.**
  Tag 82 cannot be decoded without state. Returning a sentinel
  `Term` would let it leak into analysis layers. Returning a
  typed error forces the caller to either provide a cache-aware
  wrapper (the dist crate) or fail fast.

## Notes on shape

The public API is designed against `erts/doc/guides/erl_ext_dist.md`
as the canonical reference. Wire-format structures (tag layouts,
field orders, length encodings) come from the spec; the typed
`Term` enum and the smart-constructor identity types in
`erly-symbols` are this crate's choices. Real BEAM fixtures used
in tests were borrowed verbatim from the erly-symbols crate as a
convenient source of pre-compiled bytes; the design here was not
derived from any other project.
