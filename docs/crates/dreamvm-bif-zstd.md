# dreamvm-bif-zstd

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The OTP `zstd` stdlib module, answered natively over libzstd. DREAM implements
the module's 24 low-level `-nifs([...])` primitives:
`init_compress_nif`, `compress_stream_nif`, `set_compress_parameter_nif`,
`create_cdict_nif`, `get_frame_header_nif`, ...); the real `zstd.beam` bytecode
does all the orchestration (`context/2`, `codec_loop`, `finish_1`, `stream/2`,
`flush/1`, `compress/2`, `decompress/2`, `dict/2,3`, `get_dict_id/1`,
`get_frame_header/1`) over those primitives. DREAM fake-`ok`s `zstd:on_load/0`'s
`load_nif` (in `dreamvm-interp`'s `runtime_code_loading.rs` already-loaded set)
so `zstd.beam` commits, and the `-nifs([...])` local-call BIF intercept
(`dreamvm-ir`'s lower pass, `NifStartBifIntercept`) routes the module's own local
calls to the native bodies. The `.so` never loads (ADR 0025: "NIF support" is
the Erlang-visible contract satisfied by Rust).

**Why the low-level leaves, not the high-level MFAs.** An earlier surface
intercepted `zstd:compress`/`decompress` directly with a one-shot native kernel.
That shadowed the beam, returned a single binary where OTP returns an iolist, and
could not honour `#{dictionary => ...}` or the streaming/context API. Answering
the `-nifs` leaves and letting OTP's own bytecode drive them is both simpler and
strictly more faithful: one-shot, streaming, dictionary, parameters, and frame
introspection all work through one mechanism.

The default crate is the `crypto`/`dreamvm-bif-crypto` shape (a `BIF_REGISTRY`
extended into the merged table by `dreamvm::build_bif_table`, plus inventory).
The selected term-kernel composition registers the same complete leaf set
lexically. Each selected body starts a process-owned yielding continuation,
so no `Term`, execution word, or prepared build plan crosses the provider
boundary.

## Surface (complete; no `notsup` gaps)

- **One-shot**: `compress/1,2`, `decompress/1,2` (run the beam's `codec_loop`
  over `compress_stream_nif`/`decompress_stream_nif`). Returns OTP's iolist.
- **Streaming / context**: `context/1,2`, `stream/2`, `flush/1`, `finish/2`,
  `set_parameter/3`, `get_parameter/2`, `reset/1`, `close/1`. The context is a
  `Resource<T>` (`CompressCtx`/`DecompressCtx`) wrapping a libzstd streaming
  `CCtx`/`DCtx`.
- **Dictionaries**: `dict/2,3`, `get_dict_id/1`, and the `#{dictionary => Bin |
  dict()}` compress/decompress parameter (`load_*_dictionary_nif` for a binary,
  `ref_*_dictionary_nif` for a prepared `cdict`/`ddict`, pinned alive on the
  context). Dictionary *training* is intentionally out of `m:zstd` (OTP exposes
  none either; the `zstd` CLI trains).
- **Advanced params**: all `compress_parameters()` (`windowLog`, `strategy`,
  LDM, frame flags, ...) via `set_compress_parameter_nif`; `windowLogMax` via
  `set_decompress_parameter_nif`. Previously `notsup`, now supported.
- **Frame introspection**: `get_frame_header/1`, `get_dict_id/1` (frame + dict).

`term_to_binary(T, [{compressed, zstd}])` is a SEPARATE erts surface (not
`zstd.beam`); it is not this crate's scope and is tracked elsewhere.

## Scheduler placement and dirty CPU leaves

Each `*_stream_nif` call compresses/decompresses at most one output-buffer chunk
(`ZSTD_CStreamOutSize` ~= 128 KiB) before returning, exactly as OTP marks its
stream NIFs regular (flag 0). The `codec_loop` bytecode yields between calls
under normal reduction accounting, so a large payload never monopolises a
scheduler thread. This dissolves the "compression is unbounded CPU" concern the
retired one-shot dirty kernel faced. These stream leaves and the remaining
bounded context and inspection leaves run as regular BIF continuations.

OTP marks exactly four leaves dirty CPU: loading a byte dictionary into a
compression or decompression context, and constructing a prepared compression
or decompression dictionary. In the selected composition, the continuation
first copies the complete byte source and projects the exact typed resource.
It then atomically transfers those host-owned values into DREAM's bounded,
cancellable blocking pool. The worker returns a semantic result or exception
recipe; destination-owned term construction happens only after the scheduler
rejoins the process. Admission rejection raises `system_limit`, dropping a
parked process cancels the worker, and neither path retains a process root.

## Backend (ADR 0021 necessary-FFI)

libzstd via the safe `zstd_safe` wrappers (`experimental` feature, for the
streaming/context/dict API + `ZSTD_getFrameHeader`), isolated to `backend.rs`.
No mature pure-Rust zstd *encoder* exists (`ruzstd` is decode-only). Same FFI
posture as `dreamvm-bif-crypto`'s `ring` (module-isolated), NOT ADR 0009
perf-unsafe. One direct `zstd_sys` block, `get_frame_header`, reads a header
struct out of a byte slice because `zstd_safe` does not wrap it. The operation
uses no context pointer or aliasing. The crate's `Cargo.toml` inlines the
workspace lint set with `unsafe_code = "deny"` (the workspace `forbid` cannot
be locally overridden) and opens that one function with
`#[allow(unsafe_code)]`, mirroring `dreamvm-bif-erlang`. libzstd (1.5.x) is the
same library OTP bundles, so frames interoperate.

## Ownership (`not_on_controlling_process`)

A libzstd context is single-owner in OTP (`get_zstd_context` compares the caller
pid to the creator). DREAM captures the creating process
(`owning_pid_attribution`) at `init_*_nif` and enforces the guard on every
subsequent context NIF, including close; a cross-process use raises
`error:not_on_controlling_process`. Off a scheduler slot (unit tests) there is no
ambient pid, so the guard is inert. A successful close releases the resource
exactly once; a repeated close raises `badarg`, matching OTP's live-context
lookup.

## `get_parameter/2` fidelity (OTP 29 oracle-verified)

Served from tracked set-values plus each parameter's fresh-context default
(`compressionLevel` = 3, logs/LDM = 0, `strategy` = `default`, `windowLogMax` =
27, all confirmed against OTP 29). Two deliberate matches to OTP's own
behaviour:

- **Boolean flags always read back `false`** (`checksumFlag`, `contentSizeFlag`,
  `dictIDFlag`, `enableLongDistanceMatching`), even right after being set `true`.
  OTP's `get_compress_parameter_nif` returns `res ? true : false` on
  `ZSTD_CCtx_getParameter`'s success code (`0`), not the value, so it is always
  `false`. DREAM matches the pinned behavior. The likely OTP bug is
  [noted in the upstream register](../process/upstream-issues.md#otp-zstd-boolean-parameter-readback).
- A query of an *unset* integer parameter that libzstd would silently clamp on a
  future set returns the tracked/default value. This is the one narrow case the
  tracked model need not match a live `ZSTD_CCtx_getParameter`.

## Differential (ADR 0008): a PRINCIPLED, KNOWN divergence

zstd frames are non-canonical (libzstd's output varies by version / level /
platform / whether the size is pledged), so compressed output is NOT
byte-compared to OTP's. The differential is cross-impl ROUND-TRIP + INTEROP, the
observable a user sees. `dreamvm-test/tests/zstd_diff.rs` (through real
`zstd.beam` bytecode driving the native NIFs):

- DREAM round-trip: one-shot, streaming, dictionary, advanced params.
- `get_parameter`, `get_frame_header`, `get_dict_id` match OTP 29.
- Cross-impl: DREAM frames decompress under OTP 29 `erl` (and vice versa),
  including streamed frames; and DREAM <-> the standard `zstd` CLI (v1.5.x).

Every one of those tests needs a live OTP install and skips without it, so the
committed oracle at `tests/oracles/zstd_oracle.toml` carries the same evidence
offline. `cargo xtask gen-zstd-oracle` authors it by driving the pinned OTP's
own `zstd` module, and `tests/oracle.rs` replays it through the registered NIF
default surface (`BIF_REGISTRY` lookups with the argument shapes `zstd.erl`
uses), so
the assertions run on every `cargo nextest run` with no toolchain present:

- `kind = "frame"` (8 entries): DREAM's decompress loop, driven as `zstd.erl`'s
  `codec_loop/3` drives it, recovers the plaintext from OTP's frame, and
  `get_frame_header_nif` reads the same seven header fields OTP read out of it.
  One entry is large enough to force the `{continue, Rem, Out}` arm, and the
  test asserts the loop took more than one step.
- `kind = "parameter"` (12 entries): compress and decompress defaults, reads
  after a set, the boolean read-back quirk, and both
  `{badarg, {invalid_key | invalid_value, _}}` shapes.
- `kind = "dict"` (3 entries): `getDictId_fromDict_nif` against
  `zstd:get_dict_id/1`.

`verify_zstd_oracle` is wired into `gen-all-oracles` in verify-only mode, so a
pinned-OTP bump surfaces as oracle drift rather than silence. There is no
curated carve-out; every authored field is driven.

`dreamvm/tests/zstd_daemon_offload.rs` was retired: it validated the one-shot
dirty-CPU offload, which no longer exists (the streaming NIFs are regular /
bounded), and its bare-`Scheduler` harness cannot load `zstd.beam` (now required,
since `zstd:compress` is bytecode, not a native BIF). The beam-driven path is
covered by `zstd_diff.rs`; the multi-thread codec loop by the same.

## Layer

Layer 6 (a BIF crate), depends on `dreamvm-term`, `dreamvm-error`,
`dreamvm-bif-traits`, `dreamvm-bif-macro`, `dreamvm-resources`, `dreamvm-nif`,
`erly-symbols`, `inventory`, `num-traits`, `tokio`, and the C-backed `zstd` crate
(`experimental` feature).
