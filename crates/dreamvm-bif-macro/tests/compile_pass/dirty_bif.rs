//! Compile-pass: the dirty-scheduler (`schedule = "dirty_cpu" | "dirty_io"`)
//! `#[bif]` path generates a valid shim that decodes owned args, offloads to
//! the blocking pool behind a cancellable trap, and registers via
//! `inventory::submit! { BifRegistration }`.
//!
//! This exercises the dirty expansion details that no other fixture covers:
//!
//! - owned-argument decode via `dreamvm_nif::Decode` (`Bytes`, `i64`);
//! - the trailing `token: CancelToken` passed into the inner function;
//! - omission of the fast `_bif` wrapper because a dirty BIF may trap;
//! - the shim's `fn(&[Term]) -> NativeOutcome` signature;
//! - direct execution on the off-scheduler path without a Tokio runtime.
//!
//! The consumer-crate dependency set the dirty expansion requires
//! (`dreamvm-nif`, `dreamvm-resources`, `tokio`, `dreamvm-error`) is declared in
//! this crate's dev-dependencies, mirroring a real dirty-BIF consumer.

use dreamvm_bif_macro::bif;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_nif::Bytes;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Dirty BIF definitions
// ---------------------------------------------------------------------------

/// A dirty-CPU BIF: one owned `Bytes` argument + the trailing cancel token.
/// The body checkpoints on the token (the whole point of the dirty class) and
/// returns an owned binary. `Bytes` is the owned-binary decode target;
/// `Vec<u8>` represents a BEAM list, so a binary decoded as `Vec<u8>` would be
/// `badarg`.
#[bif(module = "zstd", name = "compress", arity = 1, cost = 1, schedule = "dirty_cpu")]
fn bif_compress(data: Bytes, token: CancelToken) -> Result<Bytes, Exception> {
    if token.is_cancelled() {
        return Ok(Bytes::default());
    }
    Ok(data)
}

/// A dirty-IO BIF with two owned args of different types, confirming the
/// per-arg `Decode` decode selects each declared type independently.
#[bif(module = "demo", name = "sink", arity = 2, cost = 1, schedule = "dirty_io")]
fn bif_sink(payload: Bytes, level: i64, _token: CancelToken) -> i64 {
    payload.len() as i64 + level
}

/// An omitted return uses the unit codec on the dirty path too.
#[bif(module = "demo", name = "noop", arity = 0, cost = 1, schedule = "dirty_io")]
fn bif_noop(_token: CancelToken) {}

// ---------------------------------------------------------------------------
// Call-site exercise
// ---------------------------------------------------------------------------

fn main() {
    // The shims have the registry `BifFn` shape.
    let compress: fn(&[Term]) -> NativeOutcome = bif_compress_shim;
    let sink: fn(&[Term]) -> NativeOutcome = bif_sink_shim;
    let noop: fn(&[Term]) -> NativeOutcome = bif_noop_shim;

    // Off a scheduler slot (`owning_pid_attribution()` is `None` on a fresh
    // thread), the shim runs the body synchronously and returns its value --
    // no tokio runtime required.
    match compress(&[Term::binary(vec![1, 2, 3])]) {
        NativeOutcome::Return(term) => assert_eq!(term.as_binary(), Some([1, 2, 3].as_slice())),
        _ => panic!("off-scheduler dirty BIF must return synchronously"),
    }
    match sink(&[Term::binary(vec![1, 2, 3]), Term::int(4)]) {
        NativeOutcome::Return(term) => assert_eq!(term.as_int(), Some(7)),
        _ => panic!("typed dirty return must be encoded"),
    }
    match noop(&[]) {
        NativeOutcome::Return(term) => assert_eq!(term.as_tuple(), Some([].as_slice())),
        _ => panic!("dirty unit return must be encoded"),
    }
}
