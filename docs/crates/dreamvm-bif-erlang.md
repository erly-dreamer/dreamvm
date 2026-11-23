# dreamvm-bif-erlang

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

`dreamvm-bif-erlang` implements native BEAM built-in functions for `erlang`,
`erts_internal`, `code`, `os`, `re`, `zlib`, `atomics`, and `prim_buffer` on
`dreamvm-core-bif` (`src/core_bifs.rs`), alongside terminal
mode restoration helpers (`src/prim_tty.rs`) and the canonical OTP C-BIF
membership table (`dreamvm_core_bif::canonical_bifs`, re-exported).

Fast inline BIFs (arithmetic, comparisons, type tests, binary/tuple/map
primitives, `term_to_binary`, `binary_to_term`, `phash2`, Unicode codecs, and
actor lifecycle/tracing BIFs) live in `dreamvm-core-bif` and `dreamvm-core-exec`.
This crate owns the stateful resource-backed leaves, OS/calendar helpers,
packet parser, PCRE2/fancy-regex engines, and libz streaming codecs, retaining
all `CoreBifRegistration` slices via `dreamvm_bif_erlang::core_bif_link_anchor()`.

## Module organization and public exports

- **`src/core_bifs.rs` (`#![forbid(unsafe_code)]`)**: registers `CoreBifRegistration`
  entries backed by `CompatNativeCall` and `SharedColdResourceTable` handles for
  `erlang` (`decode_packet/3`, `md5*`, `crc32*`, `adler32*`, `universaltime*`,
  `localtime*`, `posixtime*`, `system_time`, `monotonic_time`, `time_offset`,
  `convert_time_unit`, `unique_integer`, `fun_info`, `iolist_*`,
  and runtime introspection leaves), `erts_internal`, `code` (chunk/module
  inspection via `erly-beam-format` and `dreamvm-core-code`), `os` (`getenv`,
  `putenv`, `unsetenv`, `getpid`, `type`, `version`, `system_time`, `timestamp`,
  `cmd`), `re`, `zlib`, `atomics` (direct `CoreBifEnv` + 4-way TLS-cached
  `AtomicsSlot` dispatch), and `prim_buffer`. `counters` is OTP's own
  `counters.erl` over `atomics` and the `erts_internal:counters_*` BIFs of its
  `write_concurrency` backend (`erl_bif_counters.c`), plus direct zero-lock
  `counters:{add,sub,get,put}` and `erts_internal:counters_info/1` fast paths (declining to `counters.beam` on
  invalid arguments for exact `erl_erts_errors` `error_info`): signed 64-bit
  cells that wrap across scheduler-scaled (`1..=64`, power-of-two) `128 B`-aligned
  (`#[repr(C, align(128))]`) per-thread stripes with thread-local atom and
  resource caching, and `get` summing all stripes. An `atomics` or `write_concurrency` counters array
  carries its backing size, which its references charge to the binary virtual
  heap and `info/1` reports as `memory`.
- **`src/stateless.rs`**: the `stateless_bif!` macro that registers a compat
  stateless function as a `CoreBifRegistration` and declares the entry point a
  link anchor retains. The three modules below use it.
- **`src/dist_ctrl.rs`**: `erlang:dist_ctrl_input_handler/2`,
  `dist_ctrl_get_data/1`, `dist_ctrl_get_data_notification/1`,
  `dist_ctrl_get_opt/2`, `dist_ctrl_set_opt/3`, `dist_ctrl_put_data/2` and
  `dist_get_stat/1`. DREAM terminates distribution in Rust, so no Erlang
  process is a dist controller and no connection leaves the pending state; each
  function raises what OTP's `dist.c` raises for a handle that resolves to a
  pending entry (`dreamvm-core-bif`'s `dist_entries`) or does not resolve
  (`notsup` or `badarg`, see the table in the module docs).
- **`src/dreamvm_info.rs`**: `dreamvm:build_info/0` and
  `dreamvm:resource_info/0,1`, projections of the process-wide
  `dreamvm-resources` registries (the provenance a `dreamvm build` executable
  stamps, and the `#[resource]` type counts). Every VM in the process answers
  identically. `dreamvm:native_info/0,1` needs per-VM state and belongs with
  the runtime; `dreamvm:blocking_pool_info/0` lives in `dreamvm-host-runtime`.
- **`src/term_conversions.rs`**: pure `erlang` term operations that need only
  the caller's heap: `append_element/2`, `insert_element/3`,
  `delete_element/2`, `append/2`, `subtract/2` and `list_to_ref/1`.
  `list_to_ref/1` reads `#Ref<0.A.B.C>` as `list_to_ref_1` does: each number
  wraps in 64 bits and must then fit 32, and `C` is below 2^18. Numbers that
  name a live resource or magic reference give that reference, with its
  custody; others give an ordinary reference. Other strings raise `badarg`.
  OTP's further check of the scheduler id it encodes in its own numbers has no
  DREAM counterpart, so a `C` and `B` OTP would refuse can still be accepted.
- **`canonical_bifs`** (lives in `dreamvm-core-bif` so the executor can consult it): re-exports `CANONICAL_BIFS` and `is_canonical_bif`,
  the sorted OTP 29 `bif.tab` membership table used to distinguish C-implemented
  built-ins (`erlang:is_builtin/3`) from Erlang-implemented stdlib functions.
- **`src/prim_tty.rs`**: maintains ERTS's cooked-terminal save/restore invariant
  (`save_initial_tty_mode`, `force_restore_tty`, `raw_tty_active`,
  `set_raw_tty_active`, `set_break_active`, `cook_stdout_nl`) over safe
  `rustix::termios` calls so `dreamvm-cli` exit paths (`erlang:halt`, break menu,
  signals, panics) always restore a raw interactive TTY to cooked mode.
- **`src/decode_packet.rs`**: thin `RegionOwner` / `CompatNativeCall` term
  adapter over `erly-packet`'s sans-I/O packet parser covering `raw`, `1`, `2`,
  `4`, `line`, `asn1`, `sunrm`, `cdr`, `fcgi`, `tpkt`, `ssl_tls`, `http`,
  `http_bin`, `httph`, and `httph_bin`.
- **`src/checksum.rs`**: pure `Md5Context`, `crc32_bytes`, `crc32_combine`,
  `adler32_update`, and `adler32_combine` kernels.
- **`src/os_info.rs` and `src/time_calendar.rs`**: host `os_version_triple()`
  kernel release parser and proleptic Gregorian `calendar_to_posix`,
  `os_system_time_us`, and `us_to_triple` helpers.
- **`src/zlib_mod.rs`, `src/zlib_deflate_ffi.rs`, and `src/zlib_inflate_ffi.rs`**:
  stateful `libz-sys` deflate/inflate stream owners (`RawDeflate`, `RawInflate`,
  `ZlibMode`, `EosBehavior`) backing preloaded OTP `zlib.beam`'s private
  `*_nif` leaves (`open_nif`, `close_nif`, `deflateInit_nif`, `deflateParams_nif`,
  `deflateSetDictionary_nif`, `deflateReset_nif`, `deflate_nif`,
  `inflateInit_nif`, `inflateSetDictionary_nif`, `inflateGetDictionary_nif`,
  `inflateReset_nif`, `inflate_nif`, `enqueue_nif`, and stash/controller leaves).

## Regular expressions

`src/re.rs`, `src/re_selected.rs`, and optional `src/re_pcre2.rs` (`c-pcre2`
feature) back OTP's `re:version/0`, `re:compile/1,2`, `re:inspect/2`,
`re:import/1`, `re:run/2,3`, and `re:internal_run/4` leaves while loaded OTP
`re.beam` drives `re:grun/3`, `re:replace/3,4`, and `re:split/2,3`. A global
`re:run/3` traps to `re:grun/3` as OTP's `re_run` does, compiling an inline
pattern first, so `re.erl` drives the match loop through `re:internal_run/4`.
A run bills the subject it scans, 128 bytes a reduction, where OTP bills
sixteen PCRE loop iterations a reduction; it does not yield mid-match.

- **Default pure-Rust engine (`fancy-regex`)**: translates PCRE syntax (`\Q..\E`,
  `\g{name}`, literal `[` in character classes for `prim_tty` ANSI patterns,
  `extended` mode, end-anchors, `no_auto_capture`, and newline conventions) in
  100% safe Rust and verifies all vectors in `tests/oracles/re_oracle.toml`
  against OTP 29.0.5.
- **Optional `c-pcre2` feature (`pcre2` crate)**: routes patterns requiring
  recursion, subroutine calls, `dupnames`, grapheme clusters, or PCRE2-specific
  newline verbs through `pcre2::bytes::Regex` (ADR 0027).
- **Exported pattern import (`re:import/1`)**: validates the `re-PCRE2` tuple
  header, version, and CRC before recompiling the fallback pattern and options.
  Because `pcre2::bytes::Regex` exposes no safe bytecode deserialization API,
  edited fallback source/options in version-1 exports recompile from those
  fallback fields rather than executing raw serialized PCRE2 bytecode; this
  limitation is tracked in [`docs/process/backlog.md`](../process/backlog.md)
  and `docs/reference/otp-parity-gaps.md`.

## FFI and safety

Safe Rust is enforced across `src/core_bifs.rs` (`#![forbid(unsafe_code)]`) and
all non-zlib modules. `Cargo.toml` sets `unsafe_code = "deny"` and opens
`#![allow(unsafe_code)]` in only three audited ADR 0021 modules:

- `src/zlib_deflate_ffi.rs`: wraps `libz-sys::z_stream` so `deflateParams`,
  `deflateSetDictionary`, and `deflateReset` preserve exact live stream state
  and `MemLevel` byte parity (`tests/oracles/zlib_memlevel.txt`);
- `src/zlib_inflate_ffi.rs`: wraps `libz-sys::z_stream` for OTP's exact
  `inflateInit2` window sizes, auto gzip/zlib detection, and
  `inflateGetDictionary`, clearing borrowed slice pointers after every step;
- `src/locale_ffi.rs`: `setlocale(LC_CTYPE, "")` and `nl_langinfo(CODESET)` for
  `prim_tty:setlocale/1`, serialised under one lock. As in OTP, it sets the
  host process's `LC_CTYPE` locale, also when an embedded VM opens a terminal.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5),
  `dreamvm-core-bif` (layer 5), and `dreamvm-core-code` (layer 6): term words,
  region heaps, cold resource handles, `CoreBifRegistration`, and loaded module
  metadata.
- `dreamvm-resources`: the build-provenance and resource-type registries behind
  `dreamvm:build_info/0` and `dreamvm:resource_info/0,1`.
- `erly-beam-format`, `erly-packet`, and `erly-symbols`: `.beam` chunk
  inspection, sans-I/O packet framing, and canonical atoms.
- `adler`, `crc32fast`, `chrono`, `fancy-regex`, `flate2`, `libz-sys`, `libc`,
  `rustix`, `inventory`, and optional `pcre2` (`c-pcre2`).

## Verification

- Unit and oracle tests in `re_selected.rs` (`tests/oracles/re_oracle.toml`),
  `re.rs`, `re_pcre2.rs`, `zlib_deflate_ffi.rs`, `zlib_inflate_ffi.rs`,
  `checksum.rs`, `prim_tty.rs`, `os_info.rs`, `time_calendar.rs`, and
  and `term_conversions.rs`.
- CLI differentials against pinned OTP: `dream_dist_bif_diff` (`dist_ctrl_*`) and
  `dream_term_ops_diff` (the pure term operations). `dream_dreamvm_info` (CLI
  VM) and the `dreamvm_info` host-runtime test (SDK VM) cover the `dreamvm:*`
  functions, which have no OTP counterpart.
- Dual-engine OTP 29 differential suites in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`, `interp_oracle_dual_engine_otp29`) and CLI
  differentials (`dream_compression_pkg_diff`, `dream_file_compressed_diff`,
  `dream_re_*`).

```bash
mise exec -- cargo nextest run -p dreamvm-bif-erlang
mise exec -- cargo clippy --no-deps -p dreamvm-bif-erlang --features c-pcre2 --all-targets -- -D warnings
```
