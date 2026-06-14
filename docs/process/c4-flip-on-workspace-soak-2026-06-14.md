# C4 copying-collector: comprehensive flip-default-ON workspace soak

Date: 2026-06-14
Base: `agent-slot-1` reset to main `06dcbf2a`
Flip state: `default = ["unsafe-arena"]` on `dreamvm` + `dreamvm-cli`
(C15 / `docs/design/c4-copying-collector.md` 9.11.18).

## Why this soak exists

The C4 copying collector shipped DEFAULT-ON at C15 on a *targeted*
verify: term/gc/interp tests, `just gate`, the differential 54/54, the
ASan-proven dialyzer UAF fix, and Miri on the flip branch. What C15 did
NOT independently re-confirm in this milestone-soak form was a single,
comprehensive `cargo test --workspace` under the now-default flip-ON
build, proving EVERY crate + integration test passes with the live
copying collector. This document is that comprehensive run.

## Feature-graph confirmation (the soak is genuinely flip-ON workspace-wide)

Only the top-level `dreamvm` and `dreamvm-cli` carry
`default = ["unsafe-arena"]`; the lower flip crates (`dreamvm-term`,
`-gc`, `-error`, `-interp`, `-bif-erlang`, `-mailbox`, `-sched`,
`-process`) keep `default = []` so a `--no-default-features` flip-OFF
differential build stays a flag away. A naive reading worries that
`cargo test --workspace` would then run the foundation crates' own test
binaries flip-OFF.

Cargo feature unification rules this out: within a single
`cargo test --workspace` invocation, `dreamvm`'s default `unsafe-arena`
forwards through `dreamvm-sched` -> `dreamvm-{error,interp,bif-erlang,
mailbox,...}` -> `dreamvm-term`, and a feature enabled on a crate is
enabled for ALL build units of that crate in the resolved graph --
including each crate's own `unittests` test binary. Verified two ways:

- `cargo tree -e features -p dreamvm-term --workspace` shows
  `dreamvm-term feature "unsafe-arena"` reached transitively from
  `dreamvm`'s default.
- The run executed `dreamvm-term`'s own
  `arena::tests::copy_into_equals_clone_under_raii` (and the rest of the
  `arena::tests` module, which only compiles under `unsafe-arena`) and
  they PASSED -- definitive proof the foundation test binaries built and
  ran flip-ON.

So `cargo test --workspace` (default features) IS the comprehensive
flip-ON soak.

## Command

```
cargo test --workspace --no-fail-fast
```

Default parallel execution. OTP 29.0.1 + epmd available via mise, so the
OTP-dependent probes actually ran (fewer environment skips than a bare
host). Sibling lanes were building concurrently; the run was slow but
completed.

## Result

```
PASSED  = 6245
FAILED  = 0
IGNORED = 12
EXIT CODE = 0
```

303 test binaries + 48 doc-test sets, 351 `test result:` lines, every
one `ok` with `0 failed`.

### Flip-sensitive sites explicitly confirmed green

- `tests/dialyzer_debug_info_probe.rs` -- the C15 ASan UAF site --
  `debug_info_chunk_lowers_to_core_matching_c_beam ... ok` (1.23s).
- `tests/tcp_active_once_probe.rs` -- the named parallel-load flake --
  `tcp_active_once_probe ... ok` (did NOT flake this run; no isolation
  re-run needed since it passed in the parallel run).
- `dreamvm-gc` `collector::tests::*` -- copying-collector unit tests
  (dead-cell skip, cyclic-spine, boxed-interior verifier) -- ok.
- `dreamvm-term` `arena::tests::*` -- flip-ON-only arena module -- ok.
- embedded/external EPMD + multi-node daemon probes -- ok.

### The 12 ignored (environment / known-flake self-skips, NOT failures)

`dream_dialyzer_matches_otp_against_prebuilt_plt`,
`dream_elixir_io_puts_matches_system`, `dump_ip_in_function`,
`max_heap_size_off_heap_mailbox_flood_survives`,
`mnesia_smoke_start_create_write_read`, `phase4_regex_split_diag`,
`recon_trace_calls_delivers_trace_messages`,
`redbug_trace_delivers_trace_messages`, `rolling_upgrade_live_cluster`,
`signals::tests::hibernate_resume_args_survive_gc`,
`subscriber::tests::second_init_is_a_no_op`,
`table::tests::table_hibernate_resume_args_survive_gc`. These carry
`#[ignore]` for environment or known-issue reasons unrelated to the flip
(e.g. the deferred-GC `garbage_collect/0` item in MEMORY; PLT/prebuilt
asset dependence; live-cluster harness).

## Note on the C15 "pre-existing failure"

C15 (9.11.18) documented one residual workspace-test failure:
`erts_internal_purge_module_returns_correct_op_shapes` (a v0.5 stub gap,
flagged as flip-independent). On this base (`06dcbf2a`, ahead of C15's
commit) that test now PASSES
(`erts_internal_purge_module_returns_correct_op_shapes ... ok`); the stub
gap was closed between C15 and this base. The soak tree is therefore
strictly cleaner than C15's: zero workspace-test failures.

## Classification

No failures occurred, so the classify-each-failure procedure has an empty
input set:

- (a) flip-ON-only DEFECT: **none**.
- (b) pre-existing flake: **none surfaced** (the one named flake,
  `tcp_active_once_probe`, passed in the parallel run).
- (c) environment skip: the 12 `#[ignore]`d tests above.

## Gates

- `cargo test --workspace` (flip-ON default): **6245 passed / 0 failed /
  12 ignored**, exit 0.
- `just gate`: **GREEN** -- `cargo fmt --check --all`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `check-layers`,
  `check-fixture-provenance` (168/168), `check-trace-oracle` (9 scenarios,
  OTP 29.0.1) all ok.
- Flip-OFF escape hatch preserved: `cargo build -p dreamvm
  --no-default-features` builds the `Box`-RAII reference collector (the
  ADR-0008 differential oracle path is intact).

## Verdict

**The shipped default-ON C4 copying-collector flip is COMPREHENSIVELY
SOUND across the workspace.** A full `cargo test --workspace` under the
live copying collector -- with every flip crate's own test binary built
and run flip-ON via feature unification -- is GREEN: 6245 passed, 0
failed, 12 environment/known-flake self-skips, zero flip-ON-only defects.
The C15 targeted verify is confirmed by this comprehensive soak. The
milestone stands.
