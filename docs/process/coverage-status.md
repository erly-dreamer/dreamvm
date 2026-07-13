# Coverage status -- current measured state

The single living record of DREAM's CURRENT coverage of the OTP 29.0.1 surface
(BIFs, opcodes, stdlib exports, introspection keys) vs C BEAM. Updated in place;
older dated sweeps are not kept (git history has them). Coverage != byte-match on
VM-internal values -- a NIF-absent honest `notsup` matching a real OTP build mode
COUNTS as covered (the discipline in `backlog.md` "## v0.6 scope disciplines #3").

The forward gap list (the per-cluster open items) lives in `backlog.md`
(`## BIF coverage to 100%`, `## Stdlib BIFs`, `## BIF surface gap-fill`); this doc
is the current STATE, not the work queue. The sweep tooling
(`cargo xtask bif-gap-sweep` + the stdlib-coverage sweep) re-surfaces drift on an
OTP bump -- rerun it per `otp-bump-procedure.md` and update this doc.

## BIF coverage -- 100% of the standard-OTP-29 surface

The tracked number (DREAM-`notsup`/`badarg`s where a STANDARD OTP 29 build
SUCCEEDS) is at ZERO. `cargo xtask bif-gap-sweep` (interp-aware -- it consults the
`INTERP_DISPATCH_BIFS` allow-list in `crates/xtask/src/bif_gap_sweep.rs`) reports
no `erlang:*` residual; the sole surviving gap is `wxe_util:queue_cmd/16`
(wx GUI NIF -- `error:undef` on the reference OTP 29 build without wx too, not an
"OTP-succeeds" gap).

Implemented natively (no longer `notsup`): the `socket`/`prim_socket` + `net`
modern esock surface (native `*_nif` host; `dream_socket_module_diff` /
`dream_net_module_diff`), the `zstd` module's full streaming/context/dict surface
(the real `zstd.beam` drives the native `-nifs` leaves), `jiffy` `encode/1,2` +
`decode/1,2` with the full option matrix, and the mainline crypto surface incl.
secp256k1 ECDSA/ECDH, RSA-PSS distinct-MGF1, RC4, the OTP-29 legacy block ciphers
(DES/3DES-CFB/Blowfish/RC2/SM4), PBES2 PKCS#8 decrypt, and AES-CBC/CFB/OFB
unaligned-input parity.

The mainline crypto surface also covers the PQC signature scheme **ML-DSA**
(FIPS 204: `mldsa44`/`mldsa65`/`mldsa87` via `crypto:generate_key`/`sign`/`verify`,
backed by the RustCrypto `ml-dsa` crate -- the stable signature sibling of the
shipped `ml-kem`, cross-verified against real OTP 29.0.1 signatures in
`tests/mldsa_kat.rs`). ML-DSA is advertised in `crypto:supports(public_keys)`.

The residual honest-`notsup` tail in the DEFAULT (pure-Rust) build is bounded to
what only a C backend (OpenSSL / libpcre2) or an immature/security-risky
pure-Rust crate would close -- brainpool + binary (sect*/c2*) EC curves,
**SLH-DSA** (`slh-dsa` is RC-only), ed448 (`ed448-goldilocks` is pre-release),
DSS/DSA (legacy), and the `re` PCRE2-exotic residue (recursion/DEFINE/`\R`/`\X`,
`{newline, cr|any}`). Ed25519ph is parity-by-absence -- OTP 29's crypto surface
does not expose a prehashed-EdDSA path (`ed25519ph`/`ed448ph` raise
`function_clause`). None of the residual algs are exercised by standard OTP /
Elixir / Phoenix code.

**The C-backend call is DECIDED (ADR 0026, Daniel 2026-07-04): pure-Rust OR +C.**
The optional, DEFAULT-OFF `c-openssl` feature on `dreamvm-bif-crypto` binds
OpenSSL 3.x and closes **brainpool ECDSA/ECDH (P256/320/384/512 r1|t1), binary
sect*/c2* ECDSA/ECDH, Ed448, and DSS/DSA** -- each cross-verified against OTP
29.0.1 (`tests/c_openssl_backend.rs`), advertised in `crypto:supports/*` only in
that build. The DEFAULT build is unchanged (pure-Rust, single-binary, still the
honest `notsup` above). **SLH-DSA stays `notsup` even under `c-openssl`**: the
`openssl` crate exposes no safe SLH-DSA binding (parity-by-absence-of-binding,
would need raw EVP FFI). The `re` PCRE2 residue is the sibling `c-pcre2`/libpcre2
lane under the same ADR-0026 posture.
PKCS#12 is parity-by-absence (OTP 29's `public_key` exports none). The per-module
`## Stdlib BIFs` residuals track separately below.

## Opcode coverage -- native records LANDED (interp path)

All opcodes a STANDARD OTP 29 `erlc` emits are covered. Remaining unsupported:

- `set_tuple_element/3` -- pre-OTP-29 `.beam` only; zero impact on OTP-29 code.

`executable_line/2` (opcode 183) and `debug_line/4` (opcode 184) -- the
coverage / line-debugger instrumentation markers -- now LOAD and RUN.
`cover:compile_beam/1` (OTP 27+ native coverage) rewrites a module with one
`executable_line` per executable source line; `+beam_debug_info` emits
`debug_line`. DREAM lowers both to nothing, mirroring OTP's non-JIT emulator
(`emu/ops.tab` deletes them at load time unless a coverage / line-breakpoint
mode is active). The ordinary `line` markers are retained for stack traces, so
dropping the instrumentation markers is behaviourally invisible: a
cover-compiled module computes byte-identical results. Validated by
`crates/dreamvm-interp/tests/cover_compiled.rs` against real
`cover:compile_beam` / `+beam_debug_info` fixtures (OTP 29.0.1).

Coverage COLLECTION is a separate, unimplemented substrate: the per-line
counter bump that fires when a module is loaded in a coverage mode, plus the
`code:get_coverage/2` / `code:set_coverage_mode/1` retrieval surface. DREAM
runs the instrumented code but gathers no coverage numbers, so
`cover:analyse/*` against a DREAM node would return empty/zero counts. That is
a distinct gap (native-coverage runtime), tracked separately from the
load+run parity closed here.

**Native records (OTP 29 typed records, opcodes 186-191) -- IMPLEMENTED for the
interpreter path.** `-record #name{...}` / `-export_record([...])` modules now
construct, read, update, pattern-match, and type-test native records with
OTP-faithful `badrecord`/`badfield`/`novalue` semantics. Runtime shape:
`Boxed::NativeRecord` in `dreamvm-term` (a self-describing instance carrying
module + name + export flag + field values, GC-traced by the moving collector);
the `"Recs"` beam chunk is decoded in `dreamvm-loader` into per-`DreamModule`
`RecordDef`s (defaults off-heap-detached at lowering); the six opcode arms plus
`erlang:is_record/1,2,3` live in `dreamvm-interp` / `dreamvm-bif-erlang`. The JIT
lowers the record opcodes (186-191) directly with deopt guards on failure
(`dreamvm-jit-cranelift` `shim_put_record` / `shim_get_record_elements` /
`shim_is_record_accessible` / `shim_get_record_field`); a record-bearing
function is only excluded from cross-module `CallExt` native-call inlining
(`is_native_record_op`), not from JIT lowering itself. Cross-MODULE external
records (record defined in module A, used in module B) resolve the foreign
module's `RecordDef` via `resolve_loaded_module` + the `is_exported` check,
mirroring OTP `erts_record_find_entry`. `term_to_binary` `RECORD_EXT` ETF
encoding (both directions, `dreamvm-etf` `conv.rs`) and OTP-wire-faithful
`phash2` of a record (`dreamvm-bif-erlang` `phash2.rs`) both round-trip against
OTP 29.0.1. Validated by `crates/dreamvm-interp/tests/native_records.rs` (real
fixture `native_records.beam`) in both GC configs. See
`docs/crates/dreamvm-interp.md`.

## Stdlib coverage

Every OTP 29.0.1 BIF-backed stdlib/kernel/erts-preloaded export cross-checked
against DREAM's BIF surface + interp dispatch intercepts: covered, or honest
`notsup`/`badarg` matching a NIF-absent build, or pure-Erlang-bytecode (auto-load).
The promote-per-consumer residuals (`re {offset,N}`,
`net_kernel:dflag_unicode_io/1`, the `rand` handler-map closures) are tracked in
`backlog.md` "## Stdlib BIFs" / "## Stdlib coverage gaps".

## Introspection key parity -- RESOLVED (one enumerated residual)

`statistics/1`, `process_info/1,2`, `system_info/1`, `port_info/1,2`,
`scheduler_wall_time` key shapes match OTP 29.0.1 (cross-process `process_info`
completeness verified -- `backtrace`/`stack_size`/`dictionary`/`catchlevel`/
`garbage_collection_info`/live `sequential_trace_token` all OTP-shaped; VM-internal
values like `stack_size` differ as documented). The former fix-now keys are done
(`statistics(io)` live counters, `statistics(garbage_collection)` shape-correct).
The w19 completeness census closed the `system_info/1` read-keys (`async_dist`,
`cpu_quota`, `delayed_node_table_gc`, `halt_flush_timeout`, the two
`multi_scheduling_blockers`, `trace_control_word`, `update_cpu_info`) and the
`system_flag/2` setters (`max_heap_size`, `outstanding_system_requests_limit`,
`trace_control_word`, `time_offset` finalize). The `system_info(loaded)` and
`system_info(dist)` binary text dumps are now LANDED in OTP's
`break.c::loaded` / `dist.c::distribution_info` format (DREAM's own real code
sizes / node+peer state rendered in OTP's shape -- the same "DREAM's numbers in
OTP's format" posture as `system_info(procs)`; `%T` atom quoting matched vs a
live OTP 29.0.1 probe, `dist` nonode output byte-identical). SOLE remaining
introspection residuals: `system_info(info)` (OTP's ~1 MB `=memory`/`alloc_util`
crashdump -- needs the erts `alloc_util` allocator framework DREAM lacks;
honest-`badarg`, red-guard-tested, CONTINGENT) + `system_flag(scheduler_bind_type,_)`
(needs CPU-topology + multi-scheduler binding substrate). See `backlog.md`.
DEFER-to-multi-scheduler keys (`run_queue_lengths`/`active_tasks_all`/
`microstate_accounting`) are classified in
`docs/design/beam-observability-surface.md` section 4. (`time_warp_mode` now
honours the `+C no_time_warp`/`single_time_warp`/`multi_time_warp` selection.)

**Per-surface re-verify on every OTP bump** (the `bif-gap-sweep` catches new MFAs
but NOT new keys on existing BIFs): the checklist is in `otp-bump-procedure.md`.
