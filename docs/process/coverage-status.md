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
(out-of-domain wx GUI NIF -- `error:undef` on a headless OTP 29 build too, not an
"OTP-succeeds" gap).

NIF-absent surfaces stay honest-`notsup`-matching-a-NIF-absent-OTP-build (COVERED
per the bar): `socket`/`prim_socket` (esock), `zstd`, exotic-curve / PQC crypto.
The remaining promote-per-consumer clusters (each implemented or classified
honest-`notsup` with an OTP-source citation): crypto/`public_key` exotic-curve +
PQC, `jiffy` arity-2 + option matrix, `re` PCRE2 residue + `{newline, cr|any}`,
and the per-module `## Stdlib BIFs` residuals.

## Opcode coverage -- native records LANDED (interp path)

All opcodes a STANDARD OTP 29 `erlc` emits are covered. Remaining unsupported:

- `set_tuple_element/3` -- pre-OTP-29 `.beam` only; zero impact on OTP-29 code.
- `executable_line/2`, `debug_line/4` -- coverage-instrumentation only.

**Native records (OTP 29 typed records, opcodes 186-191) -- IMPLEMENTED for the
interpreter path.** `-record #name{...}` / `-export_record([...])` modules now
construct, read, update, pattern-match, and type-test native records with
OTP-faithful `badrecord`/`badfield`/`novalue` semantics. Runtime shape:
`Boxed::NativeRecord` in `dreamvm-term` (a self-describing instance carrying
module + name + export flag + field values, GC-traced by the moving collector);
the `"Recs"` beam chunk is decoded in `dreamvm-loader` into per-`DreamModule`
`RecordDef`s (defaults off-heap-detached at lowering); the six opcode arms plus
`erlang:is_record/1,2,3` live in `dreamvm-interp` / `dreamvm-bif-erlang`. The JIT
deopts any record-bearing function to the interpreter. Validated against OTP
29.0.1 by `crates/dreamvm-interp/tests/native_records.rs` (real fixture
`native_records.beam`) in both GC configs. Deferred (documented, non-blocking):
cross-MODULE external records (record defined in module A, used in module B --
the same-module external `#?MODULE:Name{}` form works); `term_to_binary`
`RECORD_EXT` ETF encoding; OTP-wire-faithful `phash2` of a record. See
`docs/crates/dreamvm-interp.md`.

## Stdlib coverage

Every OTP 29.0.1 BIF-backed stdlib/kernel/erts-preloaded export cross-checked
against DREAM's BIF surface + interp dispatch intercepts: covered, or honest
`notsup`/`badarg` matching a NIF-absent build, or pure-Erlang-bytecode (auto-load).
The promote-per-consumer residuals (`re {offset,N}`,
`net_kernel:dflag_unicode_io/1`, the `rand` handler-map closures) are tracked in
`backlog.md` "## Stdlib BIFs" / "## Stdlib coverage gaps".

## Introspection key parity -- RESOLVED

`statistics/1`, `process_info/1,2`, `system_info/1`, `port_info/1,2`,
`scheduler_wall_time` key shapes match OTP 29.0.1 (cross-process `process_info`
completeness verified -- `backtrace`/`stack_size`/`dictionary`/`catchlevel`/
`garbage_collection_info`/live `sequential_trace_token` all OTP-shaped; VM-internal
values like `stack_size` differ as documented). The former fix-now keys are done
(`statistics(io)` live counters, `statistics(garbage_collection)` shape-correct).
DEFER-to-multi-scheduler keys (`run_queue_lengths`/`active_tasks_all`/
`microstate_accounting`) + architectural non-fixes (`time_warp_mode`) are
classified in `docs/design/beam-observability-surface.md` section 4.

**Per-surface re-verify on every OTP bump** (the `bif-gap-sweep` catches new MFAs
but NOT new keys on existing BIFs): the checklist is in `otp-bump-procedure.md`.
