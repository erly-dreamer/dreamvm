#![forbid(unsafe_code)]

//! `dreamvm:blocking_pool_info/0`: how many OS threads the VM's `Thread` homes
//! hold, against the ceiling.
//!
//! Work that may block an OS thread runs in a `Thread` home, and every such
//! home occupies one permit of the VM's `ThreadTierPool` from admission until
//! the home has published its result and drains idle. The permits in use are
//! the in-flight count and the pool's size is the ceiling:
//!
//! ```erlang
//! #{in_flight := InFlight, pool_size := PoolSize} = dreamvm:blocking_pool_info().
//! ```
//!
//! A VM that no host runtime serves has no `Thread` homes, so nothing is in
//! flight, and no pool declares a ceiling: `pool_size` is `unknown`.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifRet, BifVal, CoreBifEnv};
use dreamvm_core_word::RawWord;

use crate::native_children::NativeChildHost;

/// `dreamvm:blocking_pool_info/0`: thread-home permits in use and the pool ceiling.
///
/// stability: experimental
#[bif(raw, module = "dreamvm", name = "blocking_pool_info", arity = 0)]
fn blocking_pool_info<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let pool = NativeChildHost::for_vm(env.meta.atoms).map(|host| {
        (
            host.node.core().thread_pool().active_permits(),
            host.node.max_threads,
        )
    });
    let in_flight = env.alloc_u64(pool.map_or(0, |(in_flight, _)| in_flight as u64));
    let pool_size = match pool {
        Some((_, ceiling)) => env.alloc_u64(ceiling as u64),
        // Fixed atom names intern through the infallible table path; the only
        // `intern_atom` failure is an over-long name.
        None => RawWord::atom(env.meta.atoms.intern("unknown")),
    };
    let pairs = [
        (RawWord::atom(env.meta.atoms.intern("in_flight")), in_flight),
        (RawWord::atom(env.meta.atoms.intern("pool_size")), pool_size),
    ];
    match env.alloc_map_from_pairs(&pairs) {
        Ok(map) => env.ret_raw(map),
        Err(e) => BifRet::err(e),
    }
}

/// Keeps the `dreamvm:blocking_pool_info/0` and `dreamvm:compat_report/0`
/// registrations linked into BEAM-enabled builds of this crate (`runtime-base`
/// plus `beam-core`).
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([blocking_pool_info_shim as *const ()]).len()
        + crate::compat_report::link_anchor()
}
