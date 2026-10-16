use crate::Env;

/// A local process identifier (Rustler's `LocalPid`).
///
/// Retains DREAM's local-pid provenance together with an opaque same-VM
/// membership proof, so a pid argument or return flows through `#[bif]`
/// without reducing local authority to visible node/id fields. Rustler
/// decoding accepts only a pid owned by the current VM; remote pids are
/// `BadArg`.
///
/// Upstream Rustler's raw pid handle is `Copy`. DREAM's provenance-bearing
/// identity is `Clone`, not `Copy`; retained values therefore cannot be reused
/// accidentally by another in-process DREAM VM.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LocalPid(
    pub(crate) dreamvm_term::Pid,
    pub(crate) dreamvm_bif_traits::LocalPidDomain,
);

impl PartialOrd for LocalPid {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LocalPid {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // The wrapper implements BEAM PID ordering directly and the retained
        // domain keeps equal visible bits from distinct in-process VMs
        // separate in Rust collections.
        self.1.cmp(&other.1).then_with(|| self.0.cmp(&other.0))
    }
}

impl LocalPid {
    #[inline]
    pub(crate) fn bound(
        pid: dreamvm_term::Pid,
        domain: dreamvm_bif_traits::LocalPidDomain,
    ) -> Self {
        Self(pid, domain)
    }

    #[inline]
    pub(crate) fn belongs_to(&self, domain: &dreamvm_bif_traits::LocalPidDomain) -> bool {
        self.1.same_vm(domain) && domain.contains(&self.0)
    }

    /// Whether this local pid is alive as observed by the ordinary NIF call.
    ///
    /// Upstream takes this receiver by value, but its raw handle is `Copy`.
    /// DREAM borrows its non-`Copy` domain-bearing representation so unchanged
    /// source can make the same liveness check and then reuse the pid.
    /// Ordinary method-call syntax is compatible. Direct by-value UFCS calls
    /// and explicitly by-value function pointers need method syntax or a
    /// closure instead.
    #[inline]
    pub fn is_alive(&self, env: Env<'_>) -> bool {
        env.is_process_alive(self.clone())
    }
}
