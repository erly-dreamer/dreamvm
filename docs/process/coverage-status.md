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

## Opcode coverage -- 91.7% (132 active; 11 unsupported)

All opcodes a STANDARD OTP 29 `erlc` emits are covered. The 11 unsupported
(`docs/process/v0.6-keystones.md` opcode notes + `backlog.md` cross-cutting):

- `set_tuple_element/3` -- pre-OTP-29 `.beam` only; zero impact on OTP-29 code.
- `executable_line/2`, `debug_line/4` -- coverage-instrumentation only.
- native-record opcodes 187/188/190/191 -- stubbed as always-branch (no
  widespread OTP-29 stdlib use; `is_native_record` always branches away).
- `put_record/6` (opcode 189) -- stub: modules load cleanly, a stale call raises
  `error:{badrecord, Id}`. Full impl rated XL (needs `Repr::NativeRecord` + GC +
  the per-VM `ErtsRecordEntry` table); trigger = a real OTP-29 consumer compiles
  with native records. The actionable entry is in `backlog.md`.

## Stdlib coverage

Every OTP 29.0.1 BIF-backed stdlib/kernel/erts-preloaded export cross-checked
against DREAM's BIF surface + interp dispatch intercepts: covered, or honest
`notsup`/`badarg` matching a NIF-absent build, or pure-Erlang-bytecode (auto-load).
The promote-per-consumer residuals (`zlib:set_controlling_process/2`,
`re {offset,N}`, `net_kernel:dflag_unicode_io/1`, the `rand` handler-map closures)
are tracked in `backlog.md` "## Stdlib BIFs" / "## Stdlib coverage gaps".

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
