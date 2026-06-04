//! Boot-script preamble that wires DREAM's logger handler into OTP's
//! `logger.beam` chain.
//!
//! Every consumer that boots `:logger` -- the daemon
//! (`dreamvm-cli::daemon_cmd::run_start_apps_inner`) and the Phase 4 / 5
//! integration probes -- runs the same three-step preamble before
//! `application:ensure_all_started(kernel)`:
//!
//! 1. Start `logger_server` as a kernel process so `logger:add_handler/3`
//!    finds a live gen_server to call.
//! 2. Seed the kernel `logger` env to suppress OTP's default `logger_std_h`
//!    handler (its `logger_olp` / `logger_sup` supervision is substrate
//!    DREAM does not fully wire).
//!    ADR 0012: use `ets:insert(ac_tab, ...)` directly instead of
//!    `application:set_env/3`, which requires the `application_controller`
//!    gen_server to be running. Since `ac_tab` is a named public ETS table
//!    pre-created by `Scheduler::new`, a direct `ets:insert` writes the env
//!    without going through the gen_server. The OTP `ac_tab` object format
//!    is `{{env, App, Key}, Val}` (a 2-tuple keyed by a 3-tuple).
//! 3. Register `dream_log_handler` as the `dream_ring_buffer` handler so
//!    events route into `backend::emit` (ring buffer + `tracing` bridge).
//!
//! Before this helper, the same nine-line sequence was duplicated across
//! the daemon and three test files; a change to the preamble (a new flag
//! on `set_env`, a different handler name) would have to land in all four
//! places. Now: change here, all callers update.

use dreamvm_code_server::{ApplyEntry, BootInstruction, KernelProcessEntry};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// Build the three-instruction logger preamble.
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
    let mut out = Vec::with_capacity(3);
    if include_logger_server {
        out.push(BootInstruction::KernelProcess(KernelProcessEntry {
            name: atom(b"logger"),
            module: atom(b"logger_server"),
            function: atom(b"start_link"),
            args: vec![],
        }));
    }
    // ADR 0012: seed `kernel.logger` directly into `ac_tab` via `ets:insert`
    // instead of `application:set_env/3` (which requires the
    // `application_controller` gen_server to be running -- it isn't yet at
    // preamble time). The format matches OTP's `ac_tab` object shape:
    // `{{env, App, Key}, Val}`.
    out.push(BootInstruction::Apply(ApplyEntry {
        module: atom(b"ets"),
        function: atom(b"insert"),
        args: vec![
            EtfTerm::Atom(atom(b"ac_tab")),
            // {{env, kernel, logger}, [{handler, default, undefined}]}
            EtfTerm::Tuple(vec![
                // Key: {env, kernel, logger}
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom(b"env")),
                    EtfTerm::Atom(atom(b"kernel")),
                    EtfTerm::Atom(atom(b"logger")),
                ]),
                // Val: [{handler, default, undefined}]
                EtfTerm::List {
                    elements: vec![EtfTerm::Tuple(vec![
                        EtfTerm::Atom(atom(b"handler")),
                        EtfTerm::Atom(atom(b"default")),
                        EtfTerm::Atom(atom(b"undefined")),
                    ])],
                    tail: Box::new(EtfTerm::Nil),
                },
            ]),
        ],
    }));
    out.push(BootInstruction::Apply(ApplyEntry {
        module: atom(b"logger"),
        function: atom(b"add_handler"),
        args: vec![
            EtfTerm::Atom(atom(b"dream_ring_buffer")),
            EtfTerm::Atom(atom(b"dream_log_handler")),
            EtfTerm::Map(vec![]),
        ],
    }));
    out
}
