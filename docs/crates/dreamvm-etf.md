# dreamvm-etf

Layer: 5

## Purpose

`dreamvm-etf` is DREAM's boundary for the Erlang external term format (ETF).
It provides:

- direct encoding and decoding between 131-prefixed ETF bytes and
  `dreamvm_term::Term`;
- conversion between `dreamvm_term::Term` and `erly_etf::Term` for
  distribution and other callers that need the generic ETF tree;
- safe atom checks and configurable decode limits; and
- typed errors for malformed input, resource limits, and term shapes that ETF
  cannot carry.

`erly-etf` owns the generic wire representation. This crate owns the DREAM-term
bridge and the direct codec used by `erlang:term_to_binary/1,2` and
`erlang:binary_to_term/1,2`.

## Public surface

- `term_to_binary` and `term_to_binary_opts` encode a DREAM term without an
  intermediate ETF tree. Compression is applied by the BIF layer.
- `binary_to_term` decodes the first term and ignores trailing bytes, matching
  OTP's `binary_to_term/1` behavior.
- `binary_to_term_used` also returns the number of input bytes consumed.
- `binary_to_term_with_opts` and `binary_to_term_used_with_opts` add safe atom
  checking plus caller-selected depth and size limits. Both option-aware forms
  share the same validation path. By default the 32 MiB size bound remains
  active and nesting depth is unbounded.
- `external_term_prefix_len_with_opts` is a doc-hidden runtime seam for
  Rustler/ERTS NIF decoding. It validates and sizes exactly the first ETF term,
  bounds that consumed prefix rather than irrelevant trailing bytes, and
  rejects `COMPRESSED_EXT` at any position before inflation.
- VM-bound direct APIs encode, size, validate, and decode OTP `LOCAL_EXT`.
  Context-free APIs reject it because the block hash and compact identity
  nodes are meaningful only in the exact owning VM.
- `etf_to_dream` interns decoded atoms into a node `AtomTable`.
  `etf_to_dream_unindexed` preserves canonical atom identity without adding a
  node-local table entry.
- `etf_to_dream_with_atom` is the low-level caller-binding seam for internal
  formats that have already validated and admitted an explicit atom
  dictionary. Every ETF atom must resolve through the supplied callback; the
  converter never invents a packed index. This includes atoms carried by
  exports, local-fun metadata, pid/port/reference node identities, and native
  record metadata, in their ETF wire order.
- `dream_to_etf` converts DREAM terms to the generic ETF tree. Encoding reads
  atom names from their canonical identity and does not need an atom table.
  A payload-bearing reference publishes its weak recovery association before
  the generic tree exposes that identity.
- `dream_to_etf_for_format` uses the same iterative conversion engine but maps
  DREAM-only resource leaves to display-only synthetic ports and malformed
  internal leaves to a diagnostic placeholder. Substitution is local to the
  leaf, so a containing tuple, list, map, fun, or native record keeps its
  structure.

`prescan_atoms_safe` and `intern_atoms` operate on the ETF body after the
leading version byte. They exist for runtime integration; application code
should normally use an option-aware decoder instead.

## Selected term-boundary migration

The public-surface list above describes current production signatures. V1a
preserves the codec behavior while removing owning execution values from the
boundary:

- encoding and DREAM-to-generic conversion read a scoped `TermRef`;
- runtime decode and generic-to-DREAM conversion construct through an explicit
  destination `TermBuilder`;
- detached decode returns `OwnedTerm`, exactly a portable immediate or shared
  sealed Fragment root; and
- cross-VM conversion uses the destination factory to reclassify identities,
  reacquire leases, recanonicalize maps, and reject destination duplicates.

Outbound selected distribution consumes `OwnedTerm` through
`owned_to_etf`. The codec receives only semantic values and balanced container
events from `dreamvm-term`; it never borrows a process heap, exposes Fragment
storage, or reconstructs the legacy owning `Term`. Conversion retires the
owner on success and failure. It covers the complete public BEAM value graph,
including canonical flat and HAMT maps, local and external identities, funs,
native records, binaries, and partial bitstrings. Resource values are rejected
because DREAM's Resource representations have no canonical ETF identity.
Selected counters no longer use that representation: their canonical MagicRef
encodes as its reference shell and saves a weak recovery association before the
generic ETF tree exposes the identity.

Inbound selected distribution compiles each structurally validated generic
ETF tree into a Send-safe semantic recipe before it crosses into the
scheduler. The recipe retains canonical identities, scalar payloads,
container finish rows, and a finite term/byte admission envelope, but no ETF
tree, execution word, or heap authority. The destination scheduler admits its
atoms and creates the sole `PreparedTermBuildPlan` under local authority. This
route includes external funs and value-only local funs; invocation later
qualifies a local fun against the exact activated module generation.
When an exact same-VM counters association remains live, reference compilation
also retains its recovered MagicRef payload in that immutable recipe. Decode
does not save or mint an association. Unknown, expired, noncanonical, and
foreign identities stay ordinary references.

Selected BEAM execution reaches the direct codec through ordinary lexical
`erlang:term_to_binary/1,2` and `erlang:binary_to_term/1,2` BIF entries. Each
entry starts one process-owned yielding continuation whose argument roots are
minted once in the interpreter's generational slab. Encoding retains semantic
traversal and bounded host-codec state; decoding retains its bounded parser,
copy, and build state. Scheduler destinations admit atoms and exports, recover
or save a live same-VM MagicRef association, and settle the completed result
or exception under the running process's complete root inventory. Retry and
moving collection preserve that continuation state without replaying the BIF,
codec work, atom admission, recovery, or save effect.

A token-carrying inbound message joins its payload recipe and label recipe in
one private two-result build. The destination installs that build once, then
projects the two children into already reserved mailbox roles before either
role becomes visible. A capacity failure therefore leaves the immutable
distribution front unchanged and cannot publish a payload without its label.

The codec never exposes `ExecutionWord`, constructs through ambient arena
authority, or converts through raw or `OffHeapTerm` ownership. Compound decode
builds in the destination process or Fragment selected by the caller. The same
explicit-frame traversal and wire-order failure semantics continue to govern
scoped, resident, and detached forms.

V1a proof includes a real pinned-OTP fixture with a map above the flat-map
limit, nested list and tuple keys and values, a captured fun, signal and
cross-scheduler transfer, forced collection and yield, suspension and
cancellation, and an ETF round trip with the exact expected result. A
native-record companion covers its definition-order descriptor if the main
fixture cannot.

## Contracts

The codec supports the DREAM representations of integers, floats, atoms,
pids, ports, references, tuples, proper and improper lists, binaries,
bitstrings, maps, big integers, external funs, local closures, and native
records. DREAM-native resource records and internal sentinels are not
serializable. A Rustler resource projects as a magic reference. The direct
encoder publishes a weak association before exposing its identity and a
VM-bound decoder recovers the payload only while the original allocation
remains live. This applies to both the direct codec and the generic
distribution bridge. Raw, stale, or foreign decode remains an ordinary
reference; bytes and generic trees never own the payload.

Counters use the same MagicRef contract with their own private per-VM weak
recovery domain. Direct default-heap encode and decode, and selected generic
conversion, preserve equal identity and shared mutable state while the
allocation lives. The selected continuation-bearing BEAM routes preserve the
same contract for both counters backends. Their real-BEAM differential covers
live cross-owner aliasing and mutation, expired ordinary-reference fallback,
options, errors, ordinary and tail call shapes, large interleaved work, and
major collection against the pinned OTP.

Both the direct decoder and the generic distribution bridge reject a
`MAP_EXT` tree with duplicate keys. Generic conversion checks each converted
key before visiting that pair's value or any later pair, preserving the
decoder's wire-order atom-admission and failure boundary.

Local closures require a VM identity anchor and 16-byte `uniq`. The encoder
uses that anchor's node incarnation but always writes the init pid numbers
`(0, 0)`, matching OTP rather than exposing the process that formed the
closure. Decode recursively validates the wire creator as a pid, including
exact-current numeric bounds, then replaces it with the receiving VM's init
identity. A source-erased decode keeps only the wire node incarnation and the
normalized init numbers. Missing identity data is an error; counts and byte
lengths that do not fit their ETF wire fields also return an error rather than
truncating or panicking. Encoding a local closure is additionally bounded by
OTP's 255 free-variable ceiling, the same cap decoding enforces, so the encoder
cannot emit a `NEW_FUN_EXT` no BEAM node would read back.

OTP accepts a non-negative integer in an `EXPORT_EXT` arity field through the
largest small integer. It retains the value truncated to `u32` for the MFA and
direct re-encoding, while the callable fun header and `fun_info` expose only
the low byte. DREAM's direct codec preserves that split. The generic
`erly_etf::Export` bridge still carries `u8`, so `dream_to_etf` rejects an
external fun whose retained MFA arity exceeds 255; callers that need this
malformed-but-accepted OTP edge must use the direct codec.

`NEW_FUN_EXT` similarly decodes its legacy OldIndex and OldUniq slots as full
terms before requiring OTP-small integers, so trusted decoding preserves any
ordered atom/export side effects inside a malformed slot. DREAM retains the
low 32 bits of both legacy fields. OldIndex remains a signed `i32` distinct
from the modern unsigned fun index through the direct codec and the generic
`erly-etf` bridge. The direct decoder therefore preserves the low signed 32
bits of a wider accepted small integer without narrowing its existing
malformed-edge behavior.

`DecodeLimits::max_size_bytes` bounds the version-prefixed term a call decodes
and a compressed term's declared inflated size. Trailing bytes past that term
are outside the bound, because `binary_to_term/1,2` stops at the first complete
term and never reads them. The bound itself is a DREAM policy: OTP caps only a
`COMPRESSED_EXT` term's declared inflated size. `max_depth` is a DREAM
extension. Its default sentinel applies no depth
policy; a caller-selected finite value is still enforced. Structural
validation carries depth in an explicit frame stack, so configured limits do
not consume the Rust stack or impose a second hidden structural ceiling. The
direct term decoder also uses explicit build frames for tuples, lists, maps,
native records, exports, and new funs, so decoding mechanics do not recurse on
wire nesting and carry no private construction ceiling. Deep-term destruction,
exact comparison/hashing, and flat sizing are also iterative. Direct encoding
likewise schedules tuple siblings, list heads and tails, map pairs, fun
environments, and native-record values on an explicit worklist; a finish frame
patches each `NEW_FUN_EXT` size after its environment.
Structural deep-term clone/copy and conversion between DREAM and the generic
`erly_etf::Term` tree are iterative as well. This includes the display-only
conversion used before `io:format` and logger rendering; its resource and
diagnostic substitutions use the same leaf-first continuation engine rather
than a recursive side path. It holds one active child plus O(depth) parent
state: flat tuple, list, map, fun-environment, and record runs enter their final
output vectors directly instead of also queueing O(width) work entries. The
separate generic erly/distribution decoder retains its own ceiling pending
VM-local identity and normalization work; removing the direct-codec ceilings
does not change that boundary.

`COMPRESSED_EXT` is handled only by the outer post-version decode wrapper,
matching OTP's root-only grammar. The inflated body runs through the same
explicit-frame term decoder, a nested tag 80 is rejected, and `used` reports
the physical version-plus-compressed-stream prefix rather than the inflated
width. Atom admission and export callbacks remain incremental and in wire
order after structural validation; record identity atoms precede field values,
generic export arity is validated before its outer export callback, and new-fun
legacy slots, creator, and environment retain their wire order.

The structural scanner advances one cursor through wire order and returns the
exact width of the first term. It does not recursively size each later sibling,
so deep/wide terms remain linear. Its frames cover generic `EXPORT_EXT` arity
and `NEW_FUN_EXT` legacy children, native-record fields, pid/port/reference node
atoms, and the tail of `LIST_EXT` even when the declared list length is zero.
It applies the wire bounds OTP's own sizing pass applies before construction:
atom byte lengths, `LARGE_BIG_EXT` digit bytes, reference id words, and
`NEW_FUN_EXT` free-variable count. A payload that violates one is rejected
before any atom admission or export staging, matching where OTP's side-effect
boundary lands. The direct term decoder enforces the same bounds again, so the
tag-specific error a caller sees does not depend on which entry point ran.

The NIF prefix-sizing seam rejects both root and nested `COMPRESSED_EXT`.
OTP's Erlang decoder accepts the tag only as the root term; option-aware BIF
validation preserves that root-only rule and rejects a compressed child. The
runtime slices to the validated prefix before safe scanning, trusted atom
admission, or full decoding.

Safe decoding rejects any atom that is absent from the supplied node atom
table. The BIF and NIF adapters additionally check `EXPORT_EXT` against the
VM's active export-entry table because that state does not belong in this
format crate. An active entry is not the same as a callable function: imports
and inactive error-handler stubs can make safe decoding succeed while
`function_exported/3` remains false.

Trusted decoding admits atoms and reports each valid `EXPORT_EXT` together in
wire order. The runtime stages those MFAs immediately, including an earlier
valid sibling when a later semantic error makes the whole decode fail. Module
and function atoms are admitted before their stub, and atom-cap failure stops
both walks at that point. A complete structural sizing pass runs first, so
truncated input has no side effect. The next successful
code-index commit promotes the staged set. Module imports and exports are
promoted by the first validated load flip before `on_load`; a successful
callback promotes stubs it created, while a failed callback leaves them staged
for the next unrelated successful flip. Delete performs a flip and purge does
not, and neither removes an already-active entry. Each VM owns an independent
table.

OTP tag 121 carries a VM-seeded hash over one nested term and compresses
same-VM pid, port, and reference nodes to `NIL_EXT`. DREAM's VM-bound direct
codec validates that hash, reconstructs compact identities through the exact
`VmIdentityDomain`, supports nested wrappers and an outer compressed envelope,
and rejects foreign, corrupted, context-free, or terminal-VM use. The generic
`erly_etf::Term` bridge remains intentionally portable and rejects the tag.

Magic-resource recovery uses the same weak payload association for ordinary
and local `NEWER_REFERENCE_EXT`. Actual encoding publishes the association;
ordinary and local sizing do not. The Erlang BIF layer applies the same
association to `ref_to_list` / `list_to_ref`. Generic DREAM-to-erly conversion
publishes it for distribution, and VM-bound erly-to-DREAM conversion recovers
only an exact-current live allocation. Context-free conversion stays
source-erased and ordinary.

## Map encoding

DREAM emits map pairs in BEAM term order. This matches OTP's deterministic
encoding and makes output stable across processes and node restarts. OTP's
ordinary encoder may use runtime-specific internal hash order, which is not a
portable byte-level contract. Tests pin DREAM's output to OTP's deterministic
form.

## Trust and failure behavior

ETF is a format boundary. Malformed or truncated input returns `EtfError`; it
must not panic. Compressed decoding is bounded by both the declared inflated
size and the configured or hard size cap. Atom-table exhaustion remains a
distinct error so distribution can close a peer connection cleanly.

The crate is synchronous and sans-I/O. It performs term transforms and
byte-slice scans only.

The caller-binding converter does not own artifact validation, admission
ordering, or atom-table mutation policy. Those decisions remain with its
internal caller; this crate applies the supplied canonical binding while
constructing the term with an explicit worklist. Callback failure stops the
walk immediately, so no later atom is observed or admitted.

## Verification

- Unit and integration tests cover supported shapes, malformed input, limits,
  safe atom handling, compression, trailing-byte behavior, 100,000-level
  structural scans, exact explicit N/N+1 depth boundaries, deepest truncation,
  and a deep/wide sibling shape that detects recursive re-sizing.
  Direct-decoder tests use generated 20,000-level tuple, list, map-value,
  compressed, and malformed payloads plus 8,000 nested native-record fields
  without recursively constructing source terms; they also pin default
  unbounded decoding on a 128 KiB stack, physical `used` width, improper tails,
  deep duplicate-key `Term` equality/hashing and timing, normal deep
  destruction, and new-fun creator tag errors.
- Direct-encoder tests run 50,000-level tuple, list-head, improper-tail,
  map-value, fun-environment, and native-record shapes on a 128 KiB native
  stack. Exact shallow bytes, canonical HAMT order, invalid-term precedence,
  and `NEW_FUN_EXT` size patching pin the former recursive wire contract.
- Generic-conversion tests run 50,000-level DREAM-to-erly and erly-to-DREAM
  tuple trees on a 128 KiB native stack, including teardown. Display conversion
  adds tuple, list-head, improper-tail, map-value, fun-environment, and
  native-record-field coverage at the same depth and stack size, plus
  leaf-local resource and diagnostic substitution across small and HAMT maps.
  Strict and display width regressions cover a million-element flat tuple,
  large proper and improper lists, canonical small/HAMT map order, and a
  100,000-field native record in definition order. Mixed 50,000-level terms and
  late strict errors, including a completed compound record field before the
  error, verify bounded continuations and cleanup on the same small stack.
  Callback logs cover containers, exports, local funs, identity-node atoms, and
  native-record metadata, including exact stop-after-first-failure behavior.
- Golden tests compare tag selection and deterministic bytes with the OTP
  version pinned in `mise.toml`.
- Fuzz targets exercise the plain and option-aware decoders with arbitrary
  bytes.

OTP's `erts/emulator/beam/external.c` is the authority for tag layout and
`term_to_binary` / `binary_to_term` behavior.

## Deferred

- The safe atom scanner and direct decoder duplicate parts of ETF traversal.
  Consolidate them when the shared implementation can preserve the direct
  decoder's allocation and performance properties.
- `dream_to_etf_for_format` maps internal resources to display-only synthetic
  ports. Revisit that API when resource identity and formatting have a stable
  public contract.

## Out of scope

- Connection-local atom-cache resolution belongs to distribution.
- Compression option parsing and compression-benefit selection belong to the
  Erlang BIF layer.
- Hostile-tenant containment requires a process or OS sandbox; this crate's
  limits are correctness and resilience bounds, not a security boundary.
