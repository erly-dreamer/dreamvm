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
//! ## Current status: DEFERRED (process-tracer delivery not wired)
//!
//! `recon_trace` spawns a receiver process and passes it to `erlang:trace/3`
//! as `{tracer, ReceiverPid}`. DREAM's `erlang:trace/3` substrate has landed,
//! but the `{tracer, Pid}` delivery path is not yet wired: trace messages
//! go to an in-process sink rather than being delivered to an external process.
//!
//! Consequence: `recon_trace:calls/2` completes without error, but no trace
//! output is printed. The call-setup half works; the delivery half does not.
//!
//! The same gap affects `:dbg` and `:eprof`. All three unblock when
//! process-tracer delivery is wired in `erlang:trace/3`.
//!
//! See `docs/profilers-guide.md` -- "recon_trace:calls/2" section for the
//! full status, workaround, and timeline.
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
#[ignore = "recon_trace:calls/2 deferred: requires rebar3 + network (fetch recon \
            from hex.pm); process-tracer delivery in erlang:trace/3 {tracer,Pid} \
            is not yet wired -- trace messages go to an in-process sink, not the \
            recon_trace receiver. Run manually: bash scripts/recon_probe.sh. \
            Un-ignore when {tracer,Pid} delivery lands and scripts/recon_probe.sh \
            reports at least one trace line printed."]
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
#[ignore = "redbug deferred: same {tracer,Pid} delivery gap as recon_trace. \
            redbug (https://hex.pm/packages/redbug) is an alternative tracing \
            front-end built on erlang:trace/3 with a similar receiver-process \
            model. Both unblock with process-tracer delivery. \
            Run manually after the erlang:trace/3 {tracer,Pid} substrate lands."]
fn redbug_trace_delivers_trace_messages() {
    // Mirrors recon_trace_calls_delivers_trace_messages above.
    // redbug API: redbug:start("lists:seq/2 -> return", [{msgs, 5}]).
    unimplemented!(
        "redbug probe not yet wired; blocked on {{tracer,Pid}} delivery in erlang:trace/3"
    );
}
