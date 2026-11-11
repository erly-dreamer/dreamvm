# dreamvm-etf

Layer: 5

## Purpose

`dreamvm-etf` is DREAM's boundary for Erlang external term format (ETF).
`erly-etf` owns the generic wire tree and low-level format rules. This crate
connects selected DREAM term ownership to the wire: a scoped resident value
becomes bytes, bytes become a bounded semantic recipe for a destination
owner, and an immutable `OwnedTerm` becomes a generic ETF tree for
outbound distribution.

The crate does not construct an owning `Term`, keep an `ExecutionWord`, or
borrow a process heap after its destination scope ends.

## Public contract

Driver caller tags retain the original selected semantic recipe and lend it
to the same destination build. No owning term graph or raw execution word
passes between decode, callback completion, and mailbox publication.

- `SelectedEtfEncodeStream` incrementally encodes a scoped resident value.
  Its bounded state can yield without retaining a heap coordinate. Map events
  preserve the producer's supplied order; the resident consumer chooses flat
  array or reverse physical HAMT order, and sorts only with `deterministic`.
  Ordinary HAMT bytes depend on the runtime's private routing hash, while
  deterministic map bytes are independent of that physical representation.
  `new_external_size` uses the same semantic writer and validation with a
  counting sink. `finish_external_size` returns the uncompressed versioned
  width without an encoded body, local hash, or MagicRef recovery publication.
  The aggregate count uses the host's unsigned width, as OTP's `Uint` size
  traversal does; individual ETF fields keep their wire limits. Count-only
  scalar completion uses a qualified binary extent or normalized bignum limb
  count and actual high limb, without reading the remaining payload. String
  completion requires the producer to validate every byte and the proper list
  tail first. Other lists stream through a private patchable length header;
  closing the list checks its element count and one tail before patching.
  These methods share the ordinary header and end validation.
  Ordinary nonlocal, uncompressed contiguous output completes in one
  version-prefixed buffer that the runtime consumes directly. True scatter
  output retains admitted byte-aligned source ranges as original encoded
  chunks and finishes without flattening their payloads. Its runtime cursor
  copies only framed copied runs into the common iovec arena, advances linearly
  past scattered ranges, and preserves the arena allocation and cursor on
  owner-admission refusal. A byte-aligned partial-bit source retains its whole
  byte prefix and copies only the masked trailing byte. Local hashing,
  compression and unaligned fallbacks retain their required payload traversal. Lower finalization retains its
  owned body progress; the runtime copies and installs completed output
  without adding semantic charges for host buffer slices. Finalization stops
  at phase boundaries: copying counts input bytes, local hashing counts hashed
  input bytes, and compression budgets produced output bytes. The borrowed
  finalizer keeps its original session on typed failure or unwind; its consuming
  wrapper uses that same engine. Local hashing and compression retain their
  framed chunk terminal. Compression falls back to the original body when
  output fills its admitted ceiling or zlib cannot complete. Copied source
  byte boxes release as their flattening slice finishes. Generic retained byte
  owners and the completed compressor remain in the original finalizer until
  its resident continuation body retires outside scheduler guards. This keeps
  source-table capacity and retained backing lifetimes, not a duplicate full
  copied body, through output installation or cancellation. Retained source
  byte geometry does not measure an erased owner's complete allocation.
- `SelectedOwnedEtfEncodeSession` encodes detached immutable ownership.
  Fully byte-aligned binary occurrences retain their qualified immutable
  range as one shared `EncodedEtfChunk` payload after the ETF header. The
  original source geometry is qualified before any range normalization;
  unaligned or partial-byte occurrences retain the bounded scalar traversal.
  Header and complete payload width are admitted before cursor advancement.
  Completed segments retain their original source through frame admission,
  transport refusal, and terminal retirement. Lexical framing, local hashing,
  and compression borrow these same segments and copy only their existing
  bounded byte slices; MagicRef publication remains deferred to the consumer.
- `SelectedEtfEncodeStream::push_preencoded_owned_body` joins one completed
  version-free owned body to an enclosing semantic stream. Capacity and arity
  checks precede mutation; the caller retains the source and deferred MagicRef
  saves until the full destination frame is admitted.
- `SelectedEtfDecodeSession` parses one version-prefixed ETF term and
  produces `SelectedEtfTermBuildRecipe`. The receiving scheduler admits
  atoms and identities and builds the result under its root inventory.
  The fixed shutdown EXIT recipe uses the same postfix BuildOp authority,
  retaining the original canonical init PID directly rather than converting
  it through wire identity. Its fallible storage and scalar admission finish
  before the runtime accepts the stop action; it owns only atoms and a PID.
- When direct borrowed decoding declines, the selected decoder BIF resumes
  plan construction one postfix recipe
  operation per slice. Its term-owned builder session retains only opaque
  portable handles across yields. Between resume slices its entire partial
  builder recipe stays in move-only inert transfer custody, including pending
  staging and partial sealing. Each slice restores the original thread-bound
  builder once and repacks on yield or typed refusal. The custody move allocates
  nothing and supplies no destination inventory or heap authority. Wide tuple, list, map-pair, and native-record
  child staging and binary payload copying yield within an operation.
  Canonical-map merge ordering and key comparison also yield through the
  term-owned session. Its key-graph census advances through wide nested keys
  in bounded slices. The direct decoder already stages scalar bytes in
  bounded slices. Final reachability and placement sealing also yields;
  destination plan resolution and installation have their own admission
  boundary. Canonical-map work estimates saturate at the host counter ceiling;
  an overflowing conservative estimate does not reject valid ETF. Actual source
  dimensions, workspace admission and checked work increments keep their bounds.
- The immutable selected recipe lends its original postfix operations to the
  NIF callback-document consumer. The same direct decoder validates complete
  input before ordered atom and export admission, preserves full runtime
  export arities, and reports the first term's consumed width. No generic
  format tree or destination heap mediates callback decoding.
- `owned_to_etf` consumes an `OwnedTerm` into an `erly_etf::Term` for
  distribution. It retires the owner on both success and failure. Pending
  cons children share fallibly grown scratch storage; each frame consumes only
  its own checked suffix before publishing its completed value to its parent.
- `DecodeLimits` bounds version-prefixed input and declared inflated size.
  Size and depth have no default policy ceiling. Callers can select either
  bound explicitly; per-resume work, checked lengths, fallible storage and
  individual ETF wire widths remain enforced.
- `EtfError` reports malformed input, size and depth bounds, unsupported
  values, identity errors, and allocation or projection failures.

Immutable recipe compilation distinguishes fallible storage allocation from
permanent representation, configured-envelope and node-directory capacity
limits. Completed asynchronous consumers can retain the unchanged source and
retry allocation without repeating their host operation; permanent capacity
and identity failures remain typed terminals.

Borrowed direct decoding measures aligned input before filling the common
YoungCursor from sequential construction events. Nil, Small integers, atoms,
finite floats, normalized integers, binaries, bitstrings, strings, tuples,
lists, maps, native records, pids, ports, ordinary references, local closures
and global exports use this path.
Tuple fields and list heads fill actual destination slots; an empty list prefix
forwards its tail. The `used` tuple reports the exact first-term byte width.
Fallible inline traversal storage supports deeper nesting without native
recursion. Flat maps fill and sort actual paired fields. Large maps fill
private final leaves, partition them by the existing OTP routing hash and
construct inner nodes after all nested keys are complete. Duplicate keys
reject the unpublished result. Their initial measurement counts known leaves;
inner topology can require ordinary rollback, heap service and retry. This
matches pinned OTP `external.c`'s bottom-up map fixup, whose first size pass
also excludes inner HAMT nodes. General key hashing and ordering retain their
existing fallible semantic workspace; no separate pair or route graph is
staged. Native records fill their final cold values, definition and declaration
ordinal tuple, then canonicalize those fields in place. Synthetic definition
metadata adds no wire depth, safe-atom admission or codec work. Shared checked
identity field parsing covers legacy and modern forms without constructing
identities during measurement. It reserves a conservative cold-shell bound;
the build uses the receiving VM's existing canonical classifier and charges
actual stock. Potential MagicRef markers retain the recipe path, which holds
recovered payload custody across moving installation retries. Local-fun header
parsing also shares its bounded field reader with the recipe path. It ignores
the faulty encoded Size field as pinned OTP does, validates the encoded
creator, then uses the owning VM's stable creator anchor. Captures stream into
the final cold array without an intermediate environment bank. Header atoms
add no wire nesting; their size-pass work remains distinct from capture terms.
Global export headers share their checked reader with the recipe path.
Noncreating safe validation and trusted stub admission use the destination's
existing export registry. Stub admission does not promote an inactive export;
retry preserves that registry's idempotent publication. The resulting value
retains canonical MFA identity and zero global-export heap stock. Measurement
keeps its original `used` and depth/size options for construction, so the
build cannot select a different envelope. LOCAL wrappers use the owning VM's
exact seed and one latest pending hash boundary. Real unread wire terms close
that boundary after native-record metadata, without counting synthetic writer
events as wire children. Combined work and inspected-prefix bounds precede
hashing. Admitted LOCAL values fit the original caller allowance; larger or
corrupt inputs retain the budgeted recipe decoder and its logical hash behavior.
Compression and potential MagicRef recovery also retain that decoder.

The selected fallback accepts copied host bytes or an immutable retained
binary input. Both use the same parser, effect order, limits and continuation.
Retained bytes remain independent of a resident heap borrow through parsing
and inflation. The production BIF selects this input for supported aligned
binaries; other sources retain bounded byte copying. Direct measurement stops
when logical work or inspected prefix bytes exceed their separate bounds,
derived from the current caller allowance after reserving base and completion
debits. The byte bound is physical admission only; it adds no fee for bignum
magnitude bytes that OTP does not bill. Refused work keeps the same retained input for
bounded decoding. Admission therefore follows the existing decoder reduction
rate rather than a byte-length cutoff. Direct construction preadmits measured cold seats and publishes
through the ordinary result partition. Direct-word capacity refusal rolls
back before requesting the scheduler's existing collection lane and retrying;
trace, heap limits and complete-root refresh stay with that owner. Retry adds
no second setup debit. Successful direct and recipe decoding use the same
pinned-OTP structural work: tags in each pass, charged tuple/list links,
string characters and whole binary payload words. Inline identity, fun and
record headers retain their size-pass charges. Physical continuation advances
add no logical work, and payload word fractions accumulate across slices.
Inflation bills produced bytes, including slices that consume only framing
and produce none. Input alignment copying is a separate runtime charge.

Checked scalar wire reads, atom decoding, signed integer fields and legacy
float grammar share one internal reader. Measurement borrows UTF-8 atom
spellings and normalizes Latin-1 names in fixed storage; it creates no
canonical atom owner. The destination admits the original name only when
building the validated result. Reference parsing keeps its bounded
wire IDs in fixed storage before canonical receiving-domain classification.
Wire bitstrings ignore unused trailing padding bits, as pinned OTP does.
Both direct and recipe construction normalize those bits before the term
owner seals its exact payload. Empty BIT_BINARY_EXT remains malformed;
BINARY_EXT represents an empty binary.

The selected decoder validates structure before destination admission. It
preserves wire-order atom and export effects, rejects duplicate map keys,
and stops after the first complete term when trailing bytes are present.
A token-carrying distribution message builds its payload and label in one
private destination transaction, then publishes both roles together.

## Decode accounting

The BEAM continuation lends one scalar receipt for its actual caller allowance.
Sizing retains unsettled units across physical slices, and decode work remains
deferred until sizing succeeds. A logical trap settles that invocation's work;
sizing success settles its remaining units before decoding. A sizing error
preserves preparation and earlier traps but discards the current invocation's
unsettled sizing units, matching `decoded_size`'s error label. Context-free
format consumers use the same engine without a trapping caller budget.

LOCAL hashing follows the latest pending wrapper. An inner wrapper replaces
its outer hash, and completing it closes the size pass's implicit-node
permission. Its quantum follows pinned OTP's twelve-byte block rounding and
precedes the completing wire tag's decrement. If a partial hash exhausts the
actual allowance at the final wire term, OTP enters decoding without finishing
or verifying it. The selected BEAM decoder preserves that behavior, including
acceptance of a corrupt final hash in that case. A nonfinal hash retains its
original state through the logical trap. Postfix parent frames do not change
whether the wire term is final. Private physical slice sizes do not select hash
acceptance or replenish the original allowance.

Successful structural receipts, malformed tuple sizing, corrupt LOCAL hashes,
and logical versus physical hash boundaries have separate regression controls.
Inline typed metadata readers still accept their bounded wire forms rather
than all recursive LOCAL-wrapped metadata forms that OTP's context-free
`dec_term` calls can accept. That existing format limitation remains separate
from the qualified value and receipt boundaries.

## Identity and resource rules

VM-bound `LOCAL_EXT` uses the exact owning VM's identity domain and block
hash. Context-free input cannot interpret it. A live MagicRef may publish
or recover a weak same-VM association; bytes and generic ETF trees never own
its payload. Stale, foreign, and unknown references remain ordinary
references. Native resources with no ETF identity are rejected.

The codec covers integers, floats, atoms, pids, ports, references, tuples,
proper and improper lists, binaries, bitstrings, maps, big integers,
external and local funs, and native records. A local closure requires its
VM identity anchor and 16-byte uniq; its creator is normalized to the VM's
stable boot init process on the wire, following OTP. Both immutable and
selected encoders project that identity at output, so an older closure does
not retain a pre-boot reserved pair as its observable creator. Unregistering
the init name does not change the identity. Fun arity and environment lengths
obey ETF field limits. Unsupported shapes return typed errors rather than
truncation or panic.

## Boundaries and evidence

`dreamvm-term` owns the selected semantic graph and destination builder.
`dreamvm-atom-table` owns node-local atom admission. The interpreter and
scheduler own BIF continuation and destination installation; this crate
owns neither process scheduling nor a VM registry.

Real `.beam` execution and pinned-OTP differential tests cover the ordinary
`term_to_binary` and `binary_to_term` BIF paths, identity and MagicRef
round trips, map and fun shapes, local extensions, yielding, collection,
and cross-owner transfer. Unit tests here cover parser and semantic visitor
invariants that a BEAM fixture does not isolate. The reference format is
OTP's `erts/emulator/beam/external.c` and `external.h` at the `mise.toml`
pinned OTP version.
