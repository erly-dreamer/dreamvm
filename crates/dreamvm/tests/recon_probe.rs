//! CI probe: `recon_trace:calls/2` from the hex.pm `recon` package.
//!
//! Packages:
//!   https://hex.pm/packages/recon   (recon_trace lives here)
//!   https://hex.pm/packages/redbug  (redbug: alternative tracing front-end)
//!
//! Neither package is OTP-bundled. Fetching their `.beam` files requires
//! rebar3 or mix with network access -- not available in the standard
//! `cargo test` environment. This probe is therefore permanently `#[ignore]`d
//! and intended to be run manually via the shell script below.
//!
//! ## Manual invocation
//!
//! ```sh
//! bash scripts/recon_probe.sh
//! ```
//!
//! The script:
//!   1. Creates a scratch rebar3 project.
//!   2. Fetches `recon 2.5.6` from hex.pm.
//!   3. Compiles `recon_trace.beam` in the scratch dir.
//!   4. Runs a probe module that calls `recon_trace:calls({lists, seq, 2}, 5)`.
//!   5. Invokes `lists:seq(1, 3)` to trigger a trace event.
//!
//! ## Current status: recon runs end-to-end on DREAM (differential CLEAN)
//!
//! `recon_trace` spawns a receiver process and passes it to `erlang:trace/3`
//! as `{tracer, ReceiverPid}`. As of observability O5, DREAM's `erlang:trace/3`
//! public BIF (and the `erts_internal:trace/{3,4}` substrate it forwards to)
//! delivers trace messages to that external receiver process via
//! `ProcessTable::deliver_external` -- waking a parked receiver. The
//! `{tracer, Pid}` delivery path that this probe needs is the SAME path the O5
//! oracle (`dreamvm-sched/tests/dbg_trace_smoke_oracle.rs`) pins
//! message-for-message against OTP 29.0.1, using the identical
//! `erlang:trace_pattern/3` + `erlang:trace(Pid, true, [call, {tracer, T}])`
//! surface `recon_trace` drives. So the VM-side blocker is GONE.
//!
//! An end-to-end differential of the REAL `recon` 2.5.6 (compiled offline from
//! `~/github/ferd/recon/src` against the pinned OTP 29.0.1, run on a fresh
//! worktree binary via `dreamvm escript`) confirms the whole surface is CLEAN vs
//! OTP: `recon:proc_count/2` rankings, `recon:info/1` group keys,
//! `recon:get_state`, `recon:bin_leak`, `recon:proc_window`,
//! `recon:node_stats/4`, and crucially `recon_trace:calls/2` collecting +
//! formatting trace lines byte-identical to OTP. Two `recon_alloc` divergences
//! were found: `{allocator, erts_mmap}` returning `false` instead of `badarg`
//! (FIXED -- `recon_alloc:allocators/0` now degrades to `[]` cleanly; pinned by
//! `dreamvm-interp::runtime_system_info`'s
//! `allocator_tuple_false_names_unknown_and_erts_mmap_are_none`), and
//! `recon_alloc:memory(usage)` `badarith` (the recon `0/0` div-by-zero on
//! DREAM's empty alloc_util set -- filed under
//! `## Observability / introspection` in `docs/process/backlog.md`).
//!
//! This probe stays `#[ignore]`d for one remaining reason only: fetching
//! `recon` from hex.pm requires rebar3 + network, which the standard
//! `cargo test` environment does not provide. Run it manually via
//! `bash scripts/recon_probe.sh`.
//!
//! ## What this test would prove (green-state contract)
//!
//! When process-tracer delivery lands:
//!
//! 1. `recon_trace:calls({lists, seq, 2}, 5)` returns without exception.
//! 2. A call to `lists:seq(1, 3)` after setting up the trace causes
//!    `recon_trace` to print at least one `lists:seq/2` trace line to
//!    standard output.
//! 3. `recon_trace:clear/0` stops the trace without exception.
//!
//! The probe verifies (1) and (3) via `scripts/recon_probe.sh`; (2) requires
//! human inspection of the printed output.
//!
//! ## Why not a compile-time fixture?
//!
//! Committing `recon_trace.beam` as a test fixture (like the OTP modules in
//! `crates/dreamvm-test-fixtures/fixtures/`) would require committing a
//! community package binary that does not originate from the pinned OTP
//! toolchain. Hex.pm packages are not part of the `mise.toml`-pinned toolchain;
//! committing their `.beam` files conflates the OTP version boundary with an
//! independent release boundary and makes fixture regeneration ambiguous.
//!
//! Instead, the probe fetches recon at run time via rebar3 so the version is
//! explicit in `scripts/recon_probe.sh` and auditable in CI when CI eventually
//! runs this probe.

#[test]
#[ignore = "recon_trace:calls/2 needs rebar3 + network (fetch recon from \
            hex.pm), unavailable in the standard cargo test env. The VM-side \
            {tracer,Pid} delivery in erlang:trace/3 IS wired (O5) and pinned by \
            dbg_trace_smoke_oracle.rs against OTP 29.0.1. Run manually: \
            bash scripts/recon_probe.sh."]
fn recon_trace_calls_delivers_trace_messages() {
    // This body is never reached while the test is #[ignore]d.
    //
    // When process-tracer delivery lands:
    //   1. Build the scratch rebar3 project (same logic as scripts/recon_probe.sh).
    //   2. Load recon_trace.beam + its deps into the Scheduler.
    //   3. Set up a trace with recon_trace:calls({lists, seq, 2}, 5).
    //   4. Call lists:seq(1, 3) via the scheduler.
    //   5. Assert the recon_trace receiver process received at least one
    //      {trace, Pid, call, {lists, seq, [1,3]}} message.
    //
    // Step 1 depends on rebar3 + network; steps 2-5 follow the same Scheduler
    // harness used by telemetry_handler_fire.rs and net_adm_host_file_probe.rs.
    unimplemented!("recon_trace probe not yet wired; run bash scripts/recon_probe.sh instead");
}

#[test]
#[ignore = "redbug needs rebar3 + network (fetch redbug from hex.pm), like \
            recon. redbug (https://hex.pm/packages/redbug) is an alternative \
            tracing front-end built on the same erlang:trace/3 receiver-process \
            model, whose VM-side delivery is wired + oracle-pinned as of O5. \
            Run manually after fetching the package."]
fn redbug_trace_delivers_trace_messages() {
    // Mirrors recon_trace_calls_delivers_trace_messages above.
    // redbug API: redbug:start("lists:seq/2 -> return", [{msgs, 5}]).
    unimplemented!(
        "redbug probe not yet wired; blocked on {{tracer,Pid}} delivery in erlang:trace/3"
    );
}
