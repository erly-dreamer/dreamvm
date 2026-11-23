//! `dreamvm:blocking_pool_info/0`: how many OS threads the VM's `Thread` homes
//! hold, against the ceiling.
//!
//! Work that may block an OS thread runs in a `Thread` home, and every such
//! home holds one permit of the VM's `ThreadTierPool` for as long as its thread
//! lives. The permits in use are the in-flight count and the pool's size is
//! the ceiling:
//!
//! ```erlang
//! #{in_flight := InFlight, pool_size := PoolSize} = dreamvm:blocking_pool_info().
//! ```
//!
//! A VM that no host runtime serves has no `Thread` homes, so nothing is in
//! flight, and no pool declares a ceiling: `pool_size` is `unknown`.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::compat_v1_shim::{CompatBifArgs, CompatNativeCall, CompatOutcome};

use crate::native_children::NativeChildHost;

/// `dreamvm:blocking_pool_info/0`: thread-home permits in use and the pool ceiling.
///
/// stability: experimental
#[bif(module = "dreamvm", name = "blocking_pool_info", arity = 0, cost = 2)]
fn blocking_pool_info<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let pool = call.with_atoms(NativeChildHost::for_vm).map(|host| {
        (
            host.node.core().thread_pool().active_permits(),
            host.node.max_threads,
        )
    });
    call.return_built(|b| {
        let in_flight = b.u64(pool.map_or(0, |(in_flight, _)| in_flight as u64))?;
        let pool_size = match pool {
            Some((_, ceiling)) => b.u64(ceiling as u64)?,
            None => b.atom_str("unknown")?,
        };
        let pairs = [
            (b.atom_str("in_flight")?, in_flight),
            (b.atom_str("pool_size")?, pool_size),
        ];
        b.map_from_pairs(&pairs)
    })
}

/// Keeps the `dreamvm:blocking_pool_info/0` and `dreamvm:compat_report/0`
/// registrations linked into every VM that uses this crate.
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([blocking_pool_info_shim as *const ()]).len()
        + crate::compat_report::link_anchor()
}
