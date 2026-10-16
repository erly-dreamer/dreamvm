//! Helpers shared by the `dreamvm_test` integration tests.

/// A compiled monitor: announce `armed` (so the test can fence on it), then park
/// on a 30-second `receive ... after` and report the timeout. The announce and
/// the arm sit in one uninterrupted slot, so observing `armed` proves the timer
/// is parked at its virtual deadline. Compiled bytecode, because only a bytecode
/// `receive ... after` reads virtual time (an `erl_eval` one does not).
pub const HEARTBEAT_MONITOR: &str = "-module(heartbeat_monitor).\n\
-export([start/1]).\n\
start(Sink) ->\n\
    spawn(fun() ->\n\
        Sink ! armed,\n\
        receive after 30000 -> Sink ! {heartbeat_timeout, 1} end\n\
    end).\n";
