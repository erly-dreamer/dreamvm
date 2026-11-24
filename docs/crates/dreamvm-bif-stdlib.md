# `dreamvm-bif-stdlib`

Layer: 6 (`crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-stdlib` implements DREAM's standard-library BEAM built-in
functions and pure-Rust NIF leaves on `dreamvm-core-bif`: `erlang`,
`erts_internal`, `code`, `os`, `re`, `zlib`, `atomics`, `counters`,
`prim_buffer`, `prim_tty`, `lists`, `maps`, `erts_debug`, `asn1rt_nif`
(`asn1` feature), and `jiffy` (`json` feature).

It contributes [`EXT_STDLIB_BIF_TABLE`](../../crates/dreamvm-bif-stdlib/src/stdlib_ext.rs)
and [`ORACLE_STDLIB_BIF_TABLE`](../../crates/dreamvm-bif-stdlib/src/oracle_bifs.rs)
to `dreamvm-core-bif` via `CoreBifTableContribution`, registers
[`EtfZlibCodec`](../../crates/dreamvm-core-bif/src/registry.rs) and
[`CoreYieldingHooks`](../../crates/dreamvm-core-bif/src/registry.rs) through
`dreamvm_bif_stdlib::core_bif_link_anchor()`, and keeps all `CoreBifRegistration`
entries retained in assembled VMs.

## Capabilities and features

Default features are `["regex", "asn1", "json"]`:

- **Core stdlib, `lists`, `maps`, `erts_internal`, and `erts_debug`
  (`core_bifs.rs`, `stdlib_ext.rs`, `lists_bifs.rs`, `maps_bifs.rs`,
  `oracle_bifs.rs`, `erts_debug.rs`, `term_conversions.rs`,
  `yielding_{binary,iodata,lists,maps}.rs`)**:
  - Integer/binary/list conversions (`integer_to_binary/1,2`,
    `binary_to_integer/1,2`, `integer_to_list/1,2`, `list_to_integer/1,2`,
    `tuple_to_list/1`, `list_to_tuple/1`, `binary_to_list/1,3`, `iolist_size/1`),
    `lists:append/2`, `lists:flatten/1`, `lists:subtract/2`, `lists:reverse/1,2`,
    `lists:seq/2,3` (declining invalid/huge inputs to `lists.beam` for exact
    `error_info`), and `maps` (`get/2,3`, `find/2`, `is_key/2`, `put/3`,
    `update/3`, `remove/2`, `take/2`, `merge/2`, `from_list/1`, `to_list/1`,
    `from_keys/2`, `keys/1`, `values/1`, and `erts_internal:map_next/3`).
  - Large-input cooperative chunked continuations (`yielding_lists`,
    `yielding_maps`, `yielding_iodata`, `yielding_binary`, `oracle_bifs`) over
    `CoreYieldingBif`, keeping live words in GC-traced `roots` and billing
    power-of-two reductions without synthetic trap MFAs.
  - `decode_packet/3` adapter over `erly-etf::packet`, `checksum.rs` (`MD5`,
    `crc32`, `adler32`), `os_info.rs`, `time_calendar.rs`, `local_zone.rs`
    (`jiff`), `dist_ctrl.rs`, `dreamvm_info.rs`, `prim_buffer.rs`, `atomics`,
    and `counters`.
  - `erts_debug` (`map_info/1`, `copy_shared/2`, `unaligned_bitstring/2`,
    `dist_ext_to_term/2`, `same/2`, `flat_size/1`, `size_shared/1`).
- **Safe pure-Rust `zlib` (`zlib_mod.rs`, `zlib_deflate.rs`, `zlib_inflate.rs`)**:
  uses safe `zlib-rs` (`0` `libz-sys`, `0` `unsafe` code, `#![forbid(unsafe_code)]`)
  to back preloaded OTP `zlib.beam`'s private `*_nif` leaves across raw
  deflate (`wbits < 0`), zlib (`wbits 8..15`), gzip (`wbits 24..31`),
  `deflateSetDictionary`, `deflateParams` (`set_level`), `inflateGetDictionary`,
  and `reset`, as well as `term_to_binary/2` `[compressed]` and
  `binary_to_term` compressed ETF decoding via `EtfZlibCodec`.
- **Regular expressions (`regex` feature, `re.rs`, `re_selected.rs`, optional
  `c-pcre2` / `re_pcre2.rs`)**: backs `re:version/0`, `re:compile/1,2`,
  `re:inspect/2`, `re:import/1`, `re:run/2,3`, and `re:internal_run/4` with
  100% safe `fancy-regex` by default and optional `c-pcre2` (`pcre2`, ADR 0027)
  for recursion, subroutines, `dupnames`, and grapheme clusters. Importing a
  valid serialized regex recompiles its fallback source/options fields.
- **ASN.1 (`asn1` feature, `asn1/`)**: implements `asn1rt_nif:encode_per_complete/1`,
  `decode_ber_tlv/1`, and `encode_ber_tlv/1` in pure safe Rust, preserving
  OTP's 511-wrapper BER nesting limit.
- **JSON (`json` feature, `json/`)**: implements `jiffy:encode/1,2` and
  `jiffy:decode/1,2` matching jiffy 2.0.1's EJSON term mapping, options, and
  error tuples using an iterative stack and `num-bigint`.
- **Terminal restoration (`prim_tty.rs`, `prim_tty_caps.rs`, `prim_tty_nif.rs`)**:
  maintains ERTS cooked-TTY save/restore invariants via safe `rustix::termios`
  and `terminfo`.

## Resident map boundary

All map operations act directly on the calling actor's `RegionOwner` heap
(`FlatMap` up to `MAX_FLATMAP_ARITY = 32` pairs and `HDR_HAMT_NODE` tries above
32 pairs), using exact equality (`=:=`), `map_key_cmp` canonical ordering, and
`{badmap, _}` / `{badkey, _}` culprits. Large-map `erts_internal:map_next/3`
paths encode packed child indices against DREAM's HAMT geometry; public `maps`
iterators round-trip transparently, while raw numeric path integers are
VM-local.

## Safety and FFI

`Cargo.toml` sets `unsafe_code = "deny"` and permits `#![allow(unsafe_code)]`
only in two small audited Unix FFI modules (ADR 0021):

- `src/locale_ffi.rs`: `setlocale(LC_CTYPE, "")` and `nl_langinfo(CODESET)` for
  `prim_tty:setlocale/1`, serialized under one mutex.
- `src/display_string_ffi.rs`: `TIOCSTI` ioctl support for `erlang:display_string/2`
  `stdin` injection.

All `core_bifs.rs`, `zlib_deflate.rs`, `zlib_inflate.rs`, `stdlib_ext.rs`,
`oracle_bifs.rs`, `asn1/`, `json/`, and `yielding_*` modules enforce
`#![forbid(unsafe_code)]`.

## Verification

- `cargo nextest run -p dreamvm-bif-stdlib`: unit, oracle, and integration
  tests covering `zlib-rs` deflate/inflate, `re`, `asn1`, `jiffy`, `lists`,
  `maps`, `stdlib_ext_otp29`, checksums, and calendar conversions.
- CLI differential suites (`dream_compression_pkg_diff`, `dream_bif_oracle_replay`,
  `dream_re_*`, `dream_term_ops_diff`, `dream_dist_bif_diff`, `dream_jiffy_*`)
  and `dreamvm-core-jit` (`wave4_peripheral_bifs_otp29`,
  `interp_oracle_dual_engine_otp29`) verify parity against pinned OTP.
