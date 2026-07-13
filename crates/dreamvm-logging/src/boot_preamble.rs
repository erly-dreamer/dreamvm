//! Boot-script preamble that wires DREAM's logger handler into OTP's
//! `logger.beam` chain.
//!
//! Every consumer that boots `:logger` -- the daemon
//! (`dreamvm-cli::daemon_cmd::run_start_apps_inner`) and the Phase 4 / 5
//! integration probes -- runs the same two-step preamble before
//! `application:ensure_all_started(kernel)`:
//!
//! 1. Start `logger_server` as a kernel process so `logger:add_handler/3`
//!    finds a live gen_server to call. In real OTP the `.boot` script starts
//!    `logger_server` via a `kernelProcess` directive before the kernel app
//!    runs, so `kernel:start/2 -> logger:internal_init_logger/0` has a live
//!    server to configure; this preamble mirrors that pre-kernel start.
//! 2. Register `dreamvm_log_handler` as the `dream_ring_buffer` handler so
//!    events route into `backend::emit` (ring buffer + `tracing` bridge).
//!    This is an *additive* DREAM co-handler: it sits alongside OTP's own
//!    `default` `logger_std_h` handler, which `kernel:start/2` installs via
//!    `logger:add_handlers(kernel)` (kernel.erl:42) when no suppression env
//!    is present. DREAM no longer seeds the documented OTP disable marker
//!    `{{env, kernel, logger}, [{handler, default, undefined}]}`, so kernel's
//!    own default-handler env (synthesised by `logger:init_default_config/2`,
//!    logger.erl:1825) flows through and the native `logger_std_h` boots --
//!    `logger:get_handler_ids/0` then reports `[default, dream_ring_buffer]`,
//!    byte-faithful to OTP for `default` because it IS OTP's code on DREAM.
//!    The smoke test `tests/logger_olp_smoke.rs` and the differential test
//!    `tests/default_handler_diff.rs` pin this.
//!
//! Before this helper, the same sequence was duplicated across the daemon and
//! three test files; a change to the preamble (a different handler name) would
//! have to land in all four places. Now: change here, all callers update.

use dreamvm_code_server::{ApplyEntry, BootInstruction, KernelProcessEntry};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// Build the two-instruction logger preamble.
///
/// `include_logger_server` controls whether to prepend the
/// `KernelProcess(logger_server)` start. When a `.boot` script has already
/// run, `logger_server` is up and a second `start_link` returns
/// `{already_started, Pid}` (not a valid `start_link` return) -- pass
/// `false`. When booting from scratch (no `.boot`, no kernel preboot), pass
/// `true`.
pub fn make_logger_preamble(include_logger_server: bool) -> Vec<BootInstruction> {
    fn atom(s: &[u8]) -> Atom {
        Atom::from_utf8(s).expect("static atom name is valid utf8")
    }
    let mut out = Vec::with_capacity(2);
    if include_logger_server {
        out.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom(b"logger"),
            module: atom(b"logger_server"),
            function: atom(b"start_link"),
            args: vec![],
        }));
    }
    // NOTE: DREAM no longer seeds the OTP default-handler disable marker
    // `{{env, kernel, logger}, [{handler, default, undefined}]}` into `ac_tab`.
    // With it gone, `ensure_all_started(kernel)` runs `kernel:start/2`, whose
    // `logger:internal_init_logger/0 -> init_default_config/2` synthesises the
    // `{handler, default, logger_std_h, _}` env (logger.erl:1825) and
    // `logger:add_handlers(kernel)` (kernel.erl:42) boots OTP's native default
    // handler. `logger_sup` (the supervision `logger_std_h` needs) is started
    // by `kernel_sup` (kernel.erl:163), which DREAM's AC-driven kernel boot
    // already brings up. The `dream_ring_buffer` handler below is additive:
    // it co-exists with `default`, so the ring buffer + tracing bridge still
    // receive every event.
    out.push(BootInstruction::Apply(ApplyEntry {
        module: atom(b"logger"),
        function: atom(b"add_handler"),
        args: vec![
            EtfTerm::Atom(atom(b"dream_ring_buffer")),
            EtfTerm::Atom(atom(b"dreamvm_log_handler")),
            EtfTerm::Map(vec![]),
        ],
    }));
    out
}
