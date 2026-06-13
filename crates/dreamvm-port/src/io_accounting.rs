//! Node-wide I/O byte accounting for `erlang:statistics(io)`.
//!
//! OTP's `statistics(io)` returns `{{input, TotalBytesIn}, {output,
//! TotalBytesOut}}` -- node-wide totals of every byte that has crossed the port
//! I/O layer since VM start. The counters are the global `erts_bytes_in` /
//! `erts_bytes_out` (`erts/emulator/beam/erl_port_task.c` +
//! `erts/emulator/beam/io.c`; read in `erl_bif_info.c::statistics_1`, the
//! `am_io` arm, which sums the per-scheduler `io.in` / `io.out` aggregates).
//!
//! ## What counts as input / output in DREAM
//!
//! - **output** -- bytes written *to* a port from a BEAM process via
//!   `port_command/2` (`PortTable::write` -> `Port::write`). This is OTP's
//!   `bytes_out`: data leaving the VM toward an external program / driver.
//! - **input** -- bytes delivered *from* a port *to* a BEAM process as
//!   `{Port, {data, Bytes}}` (`PortTable::drain_port_messages`, each
//!   `PortMessage::Data`). This is OTP's `bytes_in`: data entering the VM from
//!   an external program / driver.
//!
//! DREAM's port surface is process-backed pipes (`open_port({spawn, _}, _)`).
//! Distribution and file I/O do not flow through this port layer in DREAM, so
//! they are not counted here -- matching the fact that OTP's `bytes_in/out`
//! cover the *port* driver layer, while file I/O via the `efile` driver and
//! dist traffic via the `inet`/`tcp` drivers are counted only insofar as they
//! are ports. DREAM's `inet`/`file` BIFs bypass the port driver, so their bytes
//! are out of this counter's scope; this is documented in the design doc as the
//! faithful-for-port-I/O boundary (not silently wrong: the counter is exact for
//! the port traffic it covers, and DREAM has no other port-driver byte source).

use std::sync::atomic::{AtomicU64, Ordering};

/// Total bytes delivered from ports to BEAM processes since VM start.
static BYTES_IN: AtomicU64 = AtomicU64::new(0);
/// Total bytes written from BEAM processes to ports since VM start.
static BYTES_OUT: AtomicU64 = AtomicU64::new(0);

/// Record `n` bytes received from a port (delivered to a BEAM process).
pub fn record_input(n: usize) {
    BYTES_IN.fetch_add(n as u64, Ordering::Relaxed);
}

/// Record `n` bytes written to a port via `port_command/2`.
pub fn record_output(n: usize) {
    BYTES_OUT.fetch_add(n as u64, Ordering::Relaxed);
}

/// Snapshot the node-wide I/O aggregate as `(bytes_in, bytes_out)`.
///
/// Maps onto OTP's `statistics(io) -> {{input, BytesIn}, {output, BytesOut}}`.
pub fn totals() -> (u64, u64) {
    (
        BYTES_IN.load(Ordering::Relaxed),
        BYTES_OUT.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Process-global statics: assert monotone deltas, robust to sibling tests.
    #[test]
    fn record_input_output_accumulate() {
        let (in0, out0) = totals();
        record_output(5);
        record_input(3);
        record_output(7);
        let (in1, out1) = totals();
        assert_eq!(in1 - in0, 3, "input bytes accumulate");
        assert_eq!(out1 - out0, 12, "output bytes accumulate");
    }
}
