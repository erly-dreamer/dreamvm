//! #80 logger_olp overload-protection smoke test.
//!
//! ## What is verified
//!
//! 1. **`logger_olp.beam` IR-lowering** -- the OTP 29.0.1 `logger_olp.beam` (a
//!    `gen_server` implementing the kernel overload-protection loop) can be
//!    loaded into DREAM's IR without a lowering error. This pins DREAM's IR
//!    coverage against the exact opcode set `logger_olp` uses.
//!
//! 2. **BIF primitives required by the overload detection logic** --
//!    `logger_olp`'s inner loop relies on four BIF-level operations for its
//!    load-check state machine.  The `logger_olp_probe` fixture exercises each:
//!
//!    - `process_info(self(), message_queue_len)` -- queue-length check used in
//!      `check_load/1` to decide async / sync / drop / flush mode.
//!    - `erlang:monotonic_time(microsecond)` -- timestamp used by the
//!      `?timestamp()` macro for burst-window and per-event timing.
//!    - `persistent_term:put/2` + `persistent_term:get/2` -- mode-ref storage
//!      (`get_mode/set_mode` in `logger_olp.erl`); the mode atom (`async` /
//!      `sync` / `drop`) is stored in a `persistent_term` keyed on the olp ref
//!      so that `load/2` callers can check it without sending a message to the
//!      server.
//!    - `process_flag(message_queue_data, off_heap)` and
//!      `process_flag(priority, high)` -- `logger_olp:init/1` sets
//!      `off_heap` to let messages be off-heap allocated; `flush_load/2` sets
//!      `priority` to `high` temporarily to drain the mailbox quickly.
//!
//! ## What is NOT tested here (and why)
//!
//! This file is a harness-level (`dreamvm-test-harness`) probe: it loads
//! fixtures and calls functions, but it does NOT boot a full
//! `application_controller` + `kernel_sup` tree, so it cannot start the live
//! `logger_sup` supervision the default `logger_std_h` handler needs.
//!
//! The probe here covers the BIF-level primitives (items 2a-2d above) and the
//! IR-loadability check (item 1) -- the building blocks `logger_olp` /
//! `logger_std_h` rely on. The full default-handler lifecycle (boot kernel,
//! `logger:add_handlers(kernel)` installs the native `logger_std_h`, emit an
//! event, observe it render) DOES run now that Chain A landed; that lifecycle
//! is asserted differentially against OTP 29.0.1 by the CLI-level test
//! `crates/dreamvm-cli/tests/dream_default_logger_handler_diff.rs`, which boots
//! the real `dreamvm daemon --start kernel` and compares
//! `logger:get_handler_ids/0` + `logger:get_handler_config(default)` to a
//! parallel `erl` boot.

use dreamvm_test_harness::{Harness, Term};

/// Canonical `ok` atom term for use in `expect_value` assertions.
fn ok_atom() -> Term {
    use dreamvm_term::AtomIndex;
    use erly_symbols::Atom;
    Term::from(AtomIndex::pack(Atom::from_utf8(b"ok").expect("atom"), 0, 0))
}

// ---------------------------------------------------------------------------
// 1. IR-loadability: logger_olp.beam lowers cleanly
// ---------------------------------------------------------------------------

#[test]
fn logger_olp_beam_loads_cleanly() {
    // logger_olp is a gen_server (proc_lib:start_link -> gen_server:enter_loop).
    // All of its opcodes must lower into DREAM's IR without error.  If DREAM
    // regresses on an opcode `logger_olp` uses, this test fails with an IrError
    // that names the offending instruction -- the regression is caught before
    // the gen_server lifecycle test even runs.
    let mut h = Harness::new();
    h.load_fixture("otp/logger_olp")
        .expect("otp/logger_olp.beam (OTP 29.0.1) must lower into DREAM's IR cleanly");
}

// ---------------------------------------------------------------------------
// 2a. process_info(self(), message_queue_len)
// ---------------------------------------------------------------------------

#[test]
fn logger_olp_bif_process_info_message_queue_len() {
    // logger_olp:check_load/1 calls process_info(self(), message_queue_len)
    // to decide which overload mode to apply.  The probe calls the same form,
    // asserts {message_queue_len, N} with N >= 0, and returns ok.
    //
    // Uses run_scheduled (not call) because the probe calls self() which
    // is a bif0 that requires a live process context.
    let mut h = Harness::new();
    h.load_fixture("logger_olp_probe")
        .expect("logger_olp_probe fixture must load");
    let result = h.run_scheduled("logger_olp_probe", "probe_process_info_mql", &[]);
    result.expect_value(ok_atom());
}

// ---------------------------------------------------------------------------
// 2b. erlang:monotonic_time(microsecond)
// ---------------------------------------------------------------------------

#[test]
fn logger_olp_bif_monotonic_time_microsecond() {
    // logger_olp uses ?timestamp() = erlang:monotonic_time(microsecond) for
    // burst-window and per-event timing.  The probe calls it and asserts the
    // result is an integer, then returns ok.
    //
    // Uses call (not run_scheduled) -- monotonic_time is a pure BIF that does
    // not require process context.
    let mut h = Harness::new();
    h.load_fixture("logger_olp_probe")
        .expect("logger_olp_probe fixture must load");
    let result = h.call("logger_olp_probe", "probe_monotonic_time", &[]);
    result.expect_value(ok_atom());
}

// ---------------------------------------------------------------------------
// 2c. persistent_term:put/2 + persistent_term:get/2 (mode storage)
// ---------------------------------------------------------------------------

#[test]
fn logger_olp_bif_persistent_term_mode_roundtrip() {
    // logger_olp's set_mode/get_mode use persistent_term:put/get as the
    // fast lock-free mode store.  The probe does a put -> get -> put -> get
    // round-trip and asserts correctness at each step.
    //
    // Uses run_scheduled because persistent_term dispatch requires process
    // context (the per-VM persistent_term table is accessed via the scheduler).
    let mut h = Harness::new();
    h.load_fixture("logger_olp_probe")
        .expect("logger_olp_probe fixture must load");
    let result = h.run_scheduled("logger_olp_probe", "probe_persistent_term_mode", &[]);
    result.expect_value(ok_atom());
}

// ---------------------------------------------------------------------------
// 2d. process_flag(message_queue_data, off_heap) + process_flag(priority, ...)
// ---------------------------------------------------------------------------

#[test]
fn logger_olp_bif_process_flags_accepted() {
    // logger_olp:init/1 calls process_flag(message_queue_data, off_heap).
    // logger_olp:flush_load/1 calls process_flag(priority, high) then normal.
    // Both must return the previous value without error.
    //
    // Uses run_scheduled because process_flag requires a live process record.
    let mut h = Harness::new();
    h.load_fixture("logger_olp_probe")
        .expect("logger_olp_probe fixture must load");
    let result = h.run_scheduled("logger_olp_probe", "probe_process_flags", &[]);
    result.expect_value(ok_atom());
}
