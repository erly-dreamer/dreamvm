# Check Rustler source compatibility and a DREAM-native port

This example checks the Rustler source subset used by one Elixir NIF wrapper
and shows the corresponding hand-written DREAM port. The same corpus runs three
ways and produces byte-identical ETF: on stock BEAM with Rustler, as a
hand-written DREAM `#[bif]` port, and with the unchanged Rustler crate built
through the DREAM compatibility shim.

From the DREAM repository root, run:

```console
just ported-nif
```

The check builds and runs the Rustler library with the pinned OTP and Elixir
toolchain, records its corpus, removes the shared library, then assembles two
DREAM executables (the hand-written port and the unmodified Rustler crate
through the shim), checks the Rustler executable's compatibility report, copies
each executable alone to a clean directory, and runs the same corpus. The
report proof correlates `rustler_shim = true` with the linked module, NIF
schedules and fixed report-only cost, and resource callback flags. The check
finishes with:

```text
check-ported-nif: ok
```

## The three legs of the check

1. **Stock BEAM** loads a small Rustler 0.37.4 `.so`, the reference oracle,
   meaning the trusted baseline whose observable result DREAM must match.
2. **A hand-written DREAM port** keeps the same wrapper and dispatches its
   functions to `#[bif]` Rust code linked into the application executable.
3. **The unchanged Rustler crate, built on DREAM**, is the same
   `native/rustler/src/lib.rs` the oracle compiled, byte-for-byte, linked into a
   DREAM executable through the `rustler` compatibility shim.

All three produce byte-identical corpus ETF. This proves the source exercised
here, not compatibility with every Rustler API. A separate stock-Rustler versus
DREAM-shim lifecycle probe repeats `load_nif/2` directly and through `apply/3`,
checking the `reload` and `bad_lib` reason/string shapes without imposing the
module-keyed shim lifecycle on the hand-written basename interception.
Another two-leg probe checks Rustler-only leaf contracts that a hand-written
port does not need to imitate: exact built-in atoms, truthiness, one-way atom/
term equality, Elixir-struct helpers and errors, `atoms!` expression/panic
retry behavior, option-free ETF, VM-local hashing, and portable `phash2`.
Non-map ETF bytes are compared directly; a 33-entry map is decoded and compared
by value because stock ERTS may emit HAMT order while DREAM term-sorts maps.

The same two legs also compile the published `rustler_logger` 0.4.3 crate
unchanged. Its `#[log_to_elixir]` wrapper scopes the NIF environment, and its
logging macro builds atom-keyed metadata, finds and checks OTP's
`logger_proxy`, and sends the normal Elixir log tuple. The probe observes that
tuple at the proxy and compares a normalized value, so source file and line
details do not make the check host-dependent. It deliberately does not call
`rustler_logger::log_init`; replacing the process-wide Rust panic hook is not
part of this first dependency proof.

The stock oracle follows Rustler 0.37.4's Rust 1.91 toolchain floor. That is an
upstream dependency requirement for the `.so` leg, not a change to DREAM's
workspace or source-shim MSRV.

## Source files

Start with these files:

- [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex) is the unchanged
  Elixir wrapper. It has an `@on_load` callback, calls `load_nif/2`, and keeps
  the usual `nif_error/1` fallback bodies.
- [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs) is the reference NIF
  loaded by stock BEAM and, unchanged, the source DREAM builds through the
  shim (path 3).
- [`native/dream/src/lib.rs`](native/dream/src/lib.rs) is the hand-written port
  (path 2). Its interception declaration acknowledges the wrapper's `load_nif/2`
  call, and its `#[bif]` functions provide the implementation.
- [`lib/ported_nif.ex`](lib/ported_nif.ex) owns the inputs and expected results
  used by every runtime.
- [`dream.build.toml`](dream.build.toml) assembles the hand-written port;
  [`dream.build.rustler.toml`](dream.build.rustler.toml) assembles the
  unmodified Rustler crate (`rustler_shim = true` injects the shim `[patch]`).

The [native-functions guide](../../docs/rust-interop/19-native-functions.md)
uses this fixture as the Rustler door and explains when to keep the shim path
or choose the DREAM-native door.

## What this fixture checks

The corpus runs on all three legs: binaries, signed lists, UTF-8 strings,
tuples, integers, atoms, pids, references, options, tagged results, maps,
ranges, paths, truthiness, Erlang-style options, list/tuple/map/binary/iodata
helpers, double-ended map iteration, term inspection, a call-scoped mutable
`NewBinary`, a custom codec, product and enum derives, semantic return and
error variants, aliases, bad arguments, decode/body/encode panics, a nested
direct-Term round trip, default-unbounded `binary_to_term/1` and `/2` on a
term deeper than the former DREAM ceiling, and normal/dirty timeslice
observations. The dirty
path additionally covers call-scoped terms, binaries, references, a borrowed
application decoder, recursive atoms, atom-independent and atom-bearing serde,
all five Rustler error outcomes, fresh reference creation, safe/trusted
portable ETF, and panic containment/recovery. The VM-capability probe invokes
the same dirty NIF through direct MFA, a captured external fun, `apply/2`, and
`apply/3`. A nested `maps:update_with/3` call invokes the atom-returning
DirtyIo NIF as its update callback, proving that the exact-VM handoff survives
the higher-order continuation. It also checks normal-process Env
caller/liveness, remote-pid rejection, Latin-1 atom creation and existing-only
lookup, atom text conversion, `error_tuple`, process lookup by direct pid or
registered name, fresh call-scoped references, and OTP's serial-before-number
local-pid ordering. Dirty CPU/I/O probes repeat caller identity, live/dead pid
queries, and the complete direct/name/port/remote lookup matrix.

The Rustler-only comparison additionally checks `thread::is_scheduler_thread()`
in normal, dirty CPU, dirty I/O, and module-load callback contexts. A child
host thread spawned inside dirty work reports false, showing that scheduler
context does not leak through thread creation. It also checks the feature-gated
high-level Serde surface across a load-callback binary, borrowed text, an
Elixir struct, maps, lists, options, every enum variant shape, and
non-finite-float rejection. The non-finite rows call real generated NIFs and
pin Rustler/OTP's exact asymmetry: `SerdeTerm<f32>` raises `badarg`, while
`SerdeTerm<f64>` panics during wrapper encoding and raises `nif_panicked`. A
generated precedence row discards the pending `f32` badarg and then raises
`after_nonfinite`, proving that an explicit later exception wins on both
runtimes. The lifecycle comparison also retains a resource term across module
deletion, purge, and a fresh load: the term remains an opaque reference, the
new exact resource type rejects it with `badarg`, and a newly allocated
resource works. Before that transition, ordinary safe and trusted ETF
decoding, `LOCAL_EXT`, and a textual reference recover the live exact
allocation. Those views compare and hash as the same reference, remain
interchangeable as map keys, and pass through high-level registered-name
lookup plus `Env::send`. After replacement, the new generation rejects the old
ordinary, local, and textual encodings with `badarg`; a fresh encoding recovers
through ordinary safe and trusted decoding, both dirty scheduler classes, and
an encode/decode round trip. This proves that weak reference recovery does not
bypass the exact resource-type generation lease. Its
resource-binary probe exposes field, interior, static, and empty byte windows
from one unchanged `ResourceArc`, then checks ordinary binary behavior and
retained resource decoding on stock Rustler and DREAM. It covers normal and
dirty calls, local send/clone, the 64-byte and 512-bit copied view thresholds,
nested views, final-owner destruction, selector panic, `binary:copy`, ETF
identity loss for binary-backed views, and rejection by a fresh module
generation.
Referenced storage sizes are normalized because ERTS reports its internal
resource allocation while DREAM reports the selected window; both must report
a nonzero retained owner for a nonempty source.
One separate lifecycle result releases the final BEAM owner from a short-lived
process and compares the resulting custom destructor on stock BEAM and DREAM.
The unchanged callback must run on a scheduler, create a fresh reference,
decode portable ETF, confirm direct and registered-name liveness for a local
receiver, recover a temporary live resource through ordinary ETF, and send
that receiver a message from its no-caller environment. The parent retains
only the original resource's encoded bytes; after the callback and final
`Drop`, decoding those bytes yields an ordinary reference rather than
resurrecting the allocation.
Another lifecycle result uses one stateful watched-buffer resource as an
application-shaped flow. It updates shared state, retains the allocation only
through a safe resource binary, decodes that binary in later calls, observes
one target through `down`, recovers a temporary live resource through that
callback's ordinary ETF environment, cancels a second monitor, and checks the
final destructor report. Raw pids, opaque monitor tokens, callback timing, and
allocator-specific referenced sizes are projected to stable predicates before
the stock Rustler and unchanged DREAM-shim results are compared.
It also checks one real unchanged dependency graph through `rustler_logger`
0.4.3 and its proc-macro crate. This is evidence for the exercised logging
path, not a blanket promise that arbitrary Rustler ecosystem crates work.

The shim path and the hand-written port are different migration choices:

| Rustler surface checked here | Compatibility-shim path | Hand-written DREAM path |
| --- | --- | --- |
| `#[rustler::nif]` and `rustler::init!` | Keep the Rustler declarations unchanged | Declare `#[bif]` functions and the wrapper's NIF interception |
| `Binary`, `OwnedBinary`, primitives, `String`, `Vec`, tuples, and `BigInt` | Use the supported shim codecs | Use DREAM's `Decode`, `DecodeRef`, `Encode`, `Bytes`, and `BigInt` types |
| `NewBinary` | Fill a call-scoped mutable buffer, then consume it into `Binary` or `Term` | Return DREAM `Bytes`; the checked twin produces the same final binaries |
| `Option`, tagged `Result`, `HashMap`, `RangeInclusive`, paths, `Truthy`, and `ErlOption` | Keep Rustler's ordinary value signatures and exact BEAM shapes | Use the corresponding DREAM codec types or spell the wire shape explicitly |
| `Atom`, `atoms!`, `LocalPid`, and `Reference<'call>` | Use the supported shim types; normal and dirty calls support local-pid codecs, and ordinary, dirty, and load-callback `Env::make_ref` create an environment-scoped reference wrapper | Use DREAM-native codec and ask `EnvOps` to mint from the live VM identity |
| Custom `Encoder` / `Decoder` | Keep application codec implementations; normal NIF glue calls them through Rustler's traits | Use DREAM's codec traits or expose the equivalent native signature |
| `NifMap`, `NifTuple`, `NifRecord`, `NifStruct`, `NifException` | Keep Rustler's product derives, direction attributes, tags, and modules | Accept the equivalent DREAM codec type or spell the BEAM shape explicitly |
| `NifUnitEnum`, `NifTaggedEnum`, `NifUntaggedEnum` | Keep Rustler's atom, tagged, and first-matching newtype enum codecs | Accept the equivalent DREAM codec type or spell the BEAM shape explicitly |
| `NifResult`, `Error`, `Return`, and aliases | Keep the Rustler return shapes; the corpus covers every `Error` variant, a term/result alias, and both `Return` arms | Return the intended value directly, or `Result<T, Exception>` for a raise |
| `Normal`, `DirtyCpu`, and `DirtyIo` | Keep the Rustler schedule option; repeated options use the final value | Select normal execution or `dirty_cpu` / `dirty_io` scheduling explicitly |
| `thread::is_scheduler_thread` | Query the current Rustler callback context; normal, both dirty classes, and the load callback report true | No hand-written twin is needed; this is a Rustler source-compatibility query rather than a BEAM value protocol |
| `serde` + `SerdeTerm<T>` | Keep Serde derives and the wrapper for normal NIF arguments/results, or use fallible `from_term`/`to_term`; the Rustler-only probe compares the stock and shim term shapes | Use DREAM's native codec derives for a new port; no hand-written twin is needed for this compatibility-only proof |
| `Env<'call>` + `schedule::consume_timeslice` | Keep the first `Env` parameter; normal 100% reports exhaustion and dirty reports `false` | Charge through `EnvOps` in the normal twin; dirty is a no-op |
| Process-query `Env`, `Atom`, and `LocalPid` helpers | Keep caller pid/liveness, Latin-1 atom intern/existing lookup, atom text, `error_tuple`, and serial-before-number pid ordering; local-pid codecs and caller/liveness reads also work in admitted dirty calls. Clone an Atom before a consuming helper when it is reused; `LocalPid::is_alive` borrows the domain-bearing value so unchanged code can send with it afterward | Route the same behavior through `EnvOps`; reject remote pids before the body |
| `Env::whereis_pid` | Pass a local pid or registered process-name atom from a normal or admitted dirty call; missing/dead names, a direct port term, an atom registered to a live local port, and other terms return `None`. The corpus also preserves Rustler's remote-pid `nif_panicked` edge | Compose the process-only `EnvOps` name lookup, local-pid validation, and liveness without a second registry |
| `Env::send` + `env::SendError` | From a normal or admitted dirty call, send to a `LocalPid`; live/self delivery succeeds and a dead pid returns `Err`. Retained pids are bound to their originating DREAM VM. Dirty query and send authority stay separate, and a call without the send capability rejects before message encoding | Use the NIF-specific `EnvOps::nif_send`, not general BEAM-send success-on-dead semantics |
| `Env::binary_to_term` / `binary_to_term_trusted` | Decode one portable ETF prefix in a normal NIF or load callback. The corpus checks exact consumed bytes, trailing input, safe atom lookup, trusted atom admission, active external-function checks, a valid term beyond the former default depth ceilings, malformed input, and compressed rejection. Normal, dirty-CPU, dirty-I/O, destructor, and `down` callback environments also recover an exact live same-VM resource through ordinary ETF. A trusted export staged by the load callback becomes safe-visible only after that successful load commits; visibility does not claim the function is callable. | Call the narrow `EnvOps::decode_nif_external_term` capability; do not substitute `erlang:binary_to_term` because its compression contract differs |
| Registration-only resources + `load` callback | Keep `Resource`, `#[resource_impl]`, `Env::register`, and `init!(..., load = load)`; the oracle checks exact `load_info`, exact repeated registration, manual registration, live init timeslice accounting, and fresh reference minting | Not used by the hand-written comparison port; DREAM-native resources have a different lifecycle API |
| Normal- and dirty-call `ResourceArc<T>` values | Keep `new`/`From`, owned and borrowed arguments, clone/echo returns, and `Term::try_get_resource`; the corpus checks stable reference identity, mutation, wrong/unregistered types, a handle sent to another local process, and dirty CPU/I/O construction and codecs | The comparison port uses an example-local magic reference with the same opaque shared-state behavior. Its constructor stays a short normal Env-aware BIF to mint the canonical VM-local reference; its owned read, borrowed read, and echo twins use dirty CPU/I/O. The unchanged Rustler source on stock BEAM and through the shim is the dirty-construction proof. New DREAM-native code normally uses `dreamvm_native::resources` |
| `ResourceArc::make_binary` | Return a field or slice as an ordinary BEAM binary while the binary retains the resource owner. Matching resource decoders accept the retained binary; small derived views, `binary:copy`, and ETF materialization keep the bytes but lose resource identity. DREAM strengthens the safe selector lifetime and omits the unchecked helper | Choose a DREAM-native byte owner whose lifecycle matches the application instead of depending on the Rustler compatibility allocation |
| Stateful resource lifecycle | Keep the synchronized state, `Monitor` token, `down` callback, safe resource binary, and final destructor source together. The stock/shim-only watched-buffer probe checks one complete ownership flow | Use DREAM-native resource ownership, explicit close, and owner-down behavior. Recreating Rustler's last-owner callback or binary-backed resource decoder would hide the native lifecycle rather than port it |
| Normal call arena and panic boundary | Copy `Term<'call>`, use `get_env` / same-call `in_env`, and return it directly or semantically; decode, body, and encode panics raise `nif_panicked` | Accept and return DREAM's owning `Term`; raise `nif_panicked` explicitly in the comparison twin |
| Term inspection and safe list/tuple/map/binary/iodata helpers | Keep Rustler's `TermType`, predicates, iterators, and helper calls | Inspect and construct DREAM terms through its native term/codec APIs |
| Built-in atoms, Elixir-struct helpers, ETF, and term hashes | Keep the exact accessors, `atoms!` expressions, `types::elixir_struct`, `Term::to_binary`, VM-local `hash_internal`, and portable `hash_phash2`; the stock/shim-only probe normalizes their documented portability boundaries | Use DREAM's native atom/map/ETF/hash APIs according to the port's actual protocol rather than emulating Rustler's internal hash |
| `MapIterator<'call>` | Decode or construct the double-ended iterator; the corpus normalizes traversal into content and cursor-law checks because pair order is unspecified | Snapshot the native map representation and provide the equivalent front/back walk |

Choose the shim when an existing crate stays within the supported subset and
keeping one source file for stock BEAM and DREAM is useful. Choose a
hand-written port when the code needs DREAM-native process APIs or an
unsupported Rustler surface. In the port, the Elixir module and function names
stay the same. Each DREAM `#[bif]` names the wrapper's module, function, and
arity, and the interception declaration acknowledges its `load_nif/2` call.
`dreamvm build` links either native crate and packages the Mix application into
one executable.

## Differences that need a design change

DREAM does not load a Rustler `.so` or implement the C `erl_nif` ABI. The port
is compiled into the application executable, so dynamic native-plugin loading
is not available.

The fixture exercises the call-scoped `Env` capability for
`rustler::schedule::consume_timeslice`: a normal 100% call returns `true`, while
the same call on dirty work returns `false`. Normal and admitted dirty
`Env::send` calls support same-VM local pids and report a dead destination;
general term verbs and reference verbs beyond `make_ref` are still unsupported. Normal
calls additionally expose the caller pid, local-pid liveness,
registered-process lookup, Latin-1 atom helpers, atom text conversion, and
`error_tuple`. Admitted dirty calls expose caller identity, local-pid
codecs/liveness, and registered-process lookup through query-only authority,
plus a separately admitted local-pid send capability. A dirty call without
that effect capability rejects before encoding. Load environments
have no process view. `make_ref` itself needs an Env upstream, not a caller pid; DREAM
supplies it through ordinary-call VM capability or a narrow load-callback mint.
Dirty calls borrow that reference allocator, atom admission, and portable ETF
decoder from the exact VM only while their worker arena is live. DREAM's
`Atom` and `LocalPid`
are `Clone`, not upstream `Copy`, because they own canonical identities.
Retained `LocalPid` values also carry a lightweight originating-VM identity, so
cross-VM encoding, liveness, and send are rejected rather than colliding.
Normal and admitted dirty calls use that same domain for local-pid arguments
and returns.
`NewBinary` is supported for normal and dirty
calls: its mutable builder must be consumed into `Binary` or `Term`, and the
corpus checks mutation plus a zero-length binary. DREAM safely zero-initializes
the buffer and currently copies completed nonempty bytes when freezing;
portable source must initialize every byte and cannot assume zero-copy or ERTS
small-binary placement. Rustler resource declaration, module-load registration,
normal/dirty `ResourceArc` values and codecs, callbacks after load, monitoring,
and safe resource-backed binaries work. Allocation during the load callback is
a source-verified invalid ERTS boundary and DREAM rejects it. Dirty
`ResourceArc` construction, owned and borrowed arguments, and returns use the
same checked resource identity as normal calls. Dirty
construction is compared between stock Rustler and the unchanged shim source.
The hand-written DREAM comparison deliberately constructs its example-local
magic reference in a short normal Env-aware BIF, then exercises its owned read,
borrowed read, and echo twins on dirty CPU/I/O workers.
`SerdeTerm` supports atom-bearing shapes through the same exact-VM handoff.
The load-callback probe checks a direct binary round trip. Other
initialization conversions work only when they avoid `Env` atom creation or
lookup; encoding unit/`None` and named struct/enum conversion belongs in a
normal NIF with the process capability.
The product and enum derives and hand-written custom codecs are supported for
normal NIF signatures. A timeslice request asks whether the NIF should return
soon; do not replace it with a guessed BIF cost.

It also exercises the normal-call arena through direct and aliased fallible
`Term<'call>` returns, `Return`, and application codecs. Dirty,
cross-environment, and cross-thread Term shapes are not part of this checked
surface. DREAM roots a clone of the incoming owning term; production arena
builds share compound backing, while the safe fallback may rebuild it. The
observable value remains the same on both paths.

The corpus also pins representation-sensitive edges. Rustler 0.37.4's
`Binary::from_iolist` exposes flattened bytes and encodes back to that flattened
binary rather than the original iolist shape. Map
constructors reject duplicate exact BEAM keys; decoding a map into a custom
Rust key type may be lossy if distinct BEAM keys decode equal, and visitation
order is not portable. The checked `MapIterator` cases cover empty, singleton,
mixed forward/reverse traversal, compound terms, the 32/33-entry
representation boundary, and exact-distinct numeric keys without comparing
raw traversal order. DREAM
snapshots O(map size) pairs when constructing the iterator. `Term` debug text
and hash values are runtime
diagnostics, not interchange formats, and DREAM exact-tiebreaks term ordering
where ERTS's coercing comparison ties values that are not exactly equal. The
unsafe unchecked subbinary helper remains absent under DREAM's safe-Rust
policy.

Rustler's `TermType::Binary` is a broad NIF category: it includes bitstrings
with a partial final byte. The narrower `Term::is_binary` predicate and typed
`Binary<'_>` decoder accept only whole-byte binaries. The corpus passes copied
511-bit and retained 513-bit values to the unchanged
`checksum(Binary<'_>)`; stock Rustler, the shim, and the native `&[u8]` twin
all raise exactly `badarg` without returning a partial value.

For the same reason, Rustler's `Term::hash_internal` and Rust `Hash` output are
only stable inputs inside one runtime; use `hash_phash2` for portable BEAM
partitioning. `Term::to_binary` is fresh minor-version-2 ETF and always
round-trips the value, but large-map bytes are not promised identical between
ERTS's internal HAMT traversal and DREAM's deterministic term ordering. The
leaf probe checks each boundary without turning an implementation order into a
public guarantee. Raw `get_erl_type` remains part of the declined C `sys`
surface; portable source uses `get_type` / `TermType`.

The check also exercises backing retention rather than comparing only binary
contents. The unchanged Rustler source produces
`{byte_size, referenced_byte_size, copied_referenced_byte_size}` of
`{128, 1_048_576, 128}` for a 128-byte view of a 1 MiB parent on stock ERTS and
through DREAM's shim. A second same-source probe covers lengths `0`, `1`, `64`,
`65`, and `128` plus nested views: OTP copies through 64 bytes and retains the
root allocation above that threshold. It also starts from a whole-byte binary
at bit offset one, proving that a large unaligned value keeps the original root
while still exposing canonical bytes. `binary:copy/1` deliberately releases
the retained parent. The hand-written DREAM-native example currently returns
owned `Bytes`, so its independent probe remains `{128, 128, 128}` rather than
claiming that an owned result is a view.

Rustler's handleless `OwnedEnv` and arbitrary-thread `enif_send` patterns do
not have an API-compatible replacement. Model long-lived or callback-driven
work as a DREAM native process and communicate through its mailbox instead.

The standalone `rustler::thread::is_scheduler_thread()` query is supported
without those worker APIs. It is true only while DREAM dispatches a Rustler
normal NIF, dirty CPU/I/O worker body, or load callback. An unmanaged host
thread or a direct off-slot shim call observes false. This is a context query,
not permission to use dirty VM/process capabilities; resource destructor and
`down` callback contexts remain undocumented until those callbacks exist.

An unchanged Rustler `DirtyCpu` or `DirtyIo` body ignores DREAM's synthesized
token and runs to completion. A hand-written DREAM `dirty_cpu` or `dirty_io`
BIF may instead receive a `CancelToken` and check it at bounded intervals.
Retrofitting cancellation into an unchanged Rustler body is not supported.
The unchanged dirty corpus also exercises a worker-local semantic codec arena:
`Term`, `Binary`, `Reference`, a borrowed application decoder, recursive atoms,
atom-bearing serde, all Rustler `Error` variants, fresh references, safe/trusted
portable ETF, and panic containment. DREAM detaches argv before worker handoff
and detaches the selected completion before returning to the scheduler; no
arena handle crosses a thread. The exact VM is captured at marked dispatch and
exposed only as call-bounded atom/reference/ETF plus query-only caller/pid
views; process effects and exact-generation resource authority remain separate
capabilities rather than a general process environment.
The same-source probe covers
direct MFA, captured external-fun, `apply/2`, and `apply/3` calls, plus a
`maps:update_with/3` callback that returns a newly admitted atom.
Return an explicit `Exception` from a hand-written port for failures callers
should handle; do not rely on panic text matching between runtimes.
