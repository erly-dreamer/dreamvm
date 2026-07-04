//! Node-wide socket I/O byte accounting for `erlang:statistics(io)`.
//!
//! OTP's `statistics(io)` returns `{{input, TotalBytesIn}, {output,
//! TotalBytesOut}}` -- node-wide totals of every byte that has crossed the port
//! I/O layer since VM start (the global `erts_bytes_in` / `erts_bytes_out`;
//! `erl_bif_info.c::statistics_1`, the `am_io` arm). In C BEAM the TCP/UDP
//! sockets that `gen_tcp` / `gen_udp` open ARE `inet_drv` ports, so every byte
//! `gen_tcp:send` / `recv` (and the `gen_udp` equivalents) move through the port
//! I/O layer and IS counted. A live OTP 29 oracle confirms this: a `gen_tcp`
//! send of N bytes advances the output total by N (and the peer's `recv` in the
//! same node advances the input total by N).
//!
//! ## Why this counter lives in `dreamvm-resources` (not next to the port one)
//!
//! DREAM already counts the *spawned-port* driver bytes in
//! `dreamvm_port::io_accounting` (a pair of process-global atomics). DREAM's
//! `gen_tcp` / `gen_udp` sockets, however, are NOT process-backed ports: they
//! are native tokio sockets driven by the `dreamvm-bif-inet` BIFs (layer 6).
//! Their send / recv completions run inside async trap futures that are polled
//! *off the scheduler slot* (on a tokio worker thread), where the per-VM
//! `dreamvm_bif_erlang::VmRegistries` slot-scoped thread-local is NOT installed
//! -- so bumping that per-VM counter from a socket completion would land in the
//! process-wide fallback and be invisible to an on-slot `statistics(io)` read.
//!
//! A plain process-global atomic (exactly like `dreamvm_port::io_accounting`)
//! sidesteps the slot-locality problem entirely: it is reachable from any thread
//! without an install. It cannot live in `dreamvm-port` (layer 7, and it depends
//! on `dreamvm-bif-inet`, so an inet -> port edge would invert the layering); it
//! lives here in `dreamvm-resources` (layer 5), which both the producer
//! (`dreamvm-bif-inet`, layer 6) and the `statistics(io)` reader
//! (`dreamvm-interp`, layer 7) already depend on. This mirrors the placement
//! rationale of [`crate::inet_async_inbox`] and [`crate::socket_delivery`].
//!
//! ## What counts (matches the OTP 29 oracle)
//!
//! - **output** -- payload bytes handed to a `gen_tcp:send` / `gen_udp:send`
//!   (the `inet_drv` write side).
//! - **input** -- payload bytes delivered by a `gen_tcp` / `gen_udp` recv,
//!   passive or active (the `inet_drv` read side).
//!
//! Deliberately NOT counted, matching the oracle: the modern `socket` NIF
//! module (`prim_socket`) does NOT flow through `inet_drv`, and a live oracle
//! shows `socket:send` / `recv` move the `statistics(io)` counters by ZERO;
//! DREAM's `prim_socket` path likewise bypasses this counter. File I/O is not
//! counted either -- an OTP oracle confirms a `file:write` of 100 MB does not
//! move `statistics(io)` at all (the `efile` NIF does not touch the port I/O
//! aggregates), so DREAM's `file` BIFs correctly stay out of this counter.
//!
//! ## Isolation
//!
//! Process-global, exactly like `dreamvm_port::io_accounting`: two `Scheduler`s
//! in one OS process share these totals. That is consistent with the existing
//! port counter and with DREAM's single-tenant trust model (multi-tenant is
//! v0.6-OUT). The absolute value is VM-internal and not byte-matchable to C
//! BEAM; callers compare deltas. Tests assert monotone deltas, not absolutes.

use std::sync::atomic::{AtomicU64, Ordering};

/// Total payload bytes delivered by a `gen_tcp` / `gen_udp` recv since VM start.
static BYTES_IN: AtomicU64 = AtomicU64::new(0);
/// Total payload bytes written by a `gen_tcp` / `gen_udp` send since VM start.
static BYTES_OUT: AtomicU64 = AtomicU64::new(0);

/// Record `n` payload bytes received from a `gen_tcp` / `gen_udp` socket.
///
/// A no-op when `n == 0` (a zero-byte read is EOF / no datagram, not traffic).
pub fn record_input(n: usize) {
    if n != 0 {
        BYTES_IN.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// Record `n` payload bytes written to a `gen_tcp` / `gen_udp` socket.
///
/// A no-op when `n == 0`.
pub fn record_output(n: usize) {
    if n != 0 {
        BYTES_OUT.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// Snapshot the node-wide socket I/O aggregate as `(bytes_in, bytes_out)`.
///
/// Summed into `statistics(io)` alongside the port-driver counter
/// (`dreamvm_port::io_accounting`) and the console counter
/// (`dreamvm_bif_erlang::VmRegistries`).
pub fn totals() -> (u64, u64) {
    (
        BYTES_IN.load(Ordering::Relaxed),
        BYTES_OUT.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Process-global statics: assert monotone deltas, robust to sibling tests
    // running in the same process (the same discipline as
    // `dreamvm_port::io_accounting`'s test).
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

    #[test]
    fn zero_byte_transfers_are_not_counted() {
        let (in0, out0) = totals();
        record_output(0);
        record_input(0);
        let (in1, out1) = totals();
        assert_eq!(in1, in0, "a zero-byte recv must not move the input total");
        assert_eq!(
            out1, out0,
            "a zero-byte send must not move the output total"
        );
    }
}
