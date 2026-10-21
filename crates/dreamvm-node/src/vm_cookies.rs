//! Distribution cookie selection from the VM's original auth owner.
//!
//! Managed selection queries the actual registered auth process through the
//! original VM callback path. Its loaded helper classifies the value on the VM,
//! so only an atom cookie crosses ETF; arbitrary raw cookie graphs stay in auth.
//! Registered-but-initializing auth therefore retains the ordinary mailbox wait.
//! The runtime must drive that same VM while awaiting this callback.
//!
//! An absent managed auth process selects `nocookie`. An unmanaged native host
//! reads its original explicit seed, with `None` retaining the construction cookie
//! and an explicit empty atom selecting empty-cookie authentication. Rejection
//! never substitutes the construction cookie. Dropping a dispatched callback
//! waiter discards its outcome without canceling the accepted auth operation.

use std::sync::Arc;

use dreamvm_bif_erlang::vm_registries::{CookieOwner, VmRegistries};
use dreamvm_distribution::client::DistCookieResolver;
use erly_symbols::NodeName;

/// Resolve distribution cookies through the actual managed or native owner.
///
/// Install with [`DreamNode::with_cookie_resolver`](crate::DreamNode::with_cookie_resolver).
pub struct VmCookieResolver {
    /// The original unmanaged capability and immutable launch metadata.
    registries: Arc<VmRegistries>,
    callback: Option<(
        dreamvm_sched::NativeCallbackHandle,
        dreamvm_process::ProcessServices,
    )>,
}

impl VmCookieResolver {
    /// Resolve cookies from an unmanaged native VM's original capability.
    /// Add [`Self::with_auth_queries`] when the VM runs a managed auth process.
    #[must_use]
    pub fn new(registries: Arc<VmRegistries>) -> Self {
        Self {
            registries,
            callback: None,
        }
    }

    /// Query the actual managed auth process through the original VM callback.
    /// The runtime must continue driving its scheduler while this query waits.
    #[must_use]
    pub fn with_auth_queries(
        mut self,
        callback: dreamvm_sched::NativeCallbackHandle,
        services: dreamvm_process::ProcessServices,
    ) -> Self {
        self.callback = Some((callback, services));
        self
    }
}

impl std::fmt::Debug for VmCookieResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the cookies themselves; a `Debug` of a node or dialer
        // must not leak the shared secret into a log line.
        f.debug_struct("VmCookieResolver").finish_non_exhaustive()
    }
}

fn native_cookie_for(
    registries: &VmRegistries,
    peer_node: &NodeName,
) -> Result<Option<String>, erly_erldist::CookieResolverError> {
    use dreamvm_bif_erlang::vm_registries::{CookieProjectionError, CookieStore};
    use erly_erldist::CookieResolverError;
    let value = {
        let store = registries
            .cookies
            .read()
            .map_err(|_| CookieResolverError::Unavailable)?;
        if !matches!(store.owner, CookieOwner::Native) {
            return Ok(Some("nocookie".to_owned()));
        }
        store
            .cookie_for(peer_node.clone().into())
            .map_err(|error| match error {
                CookieProjectionError::InvalidCookie => CookieResolverError::InvalidCookie,
                CookieProjectionError::Unavailable => CookieResolverError::Unavailable,
            })?
    };
    CookieStore::project(value.as_ref()).map_err(|error| match error {
        CookieProjectionError::InvalidCookie => CookieResolverError::InvalidCookie,
        CookieProjectionError::Unavailable => CookieResolverError::Unavailable,
    })
}

impl DistCookieResolver for VmCookieResolver {
    fn cookie_for(&self, peer_node: &NodeName) -> erly_erldist::AcceptCookieFuture {
        let peer_node = peer_node.clone();
        let callback = self.callback.clone();
        let registries = Arc::clone(&self.registries);
        Box::pin(async move {
            use erly_erldist::CookieResolverError;
            use erly_etf::Term;
            use erly_symbols::Atom;
            if let Some((callback, services)) = callback
                && services
                    .whereis_name(&dreamvm_term::AtomIndex::pack(Atom::known("auth"), 0, 0))
                    .is_some()
            {
                // Classify the original value on the VM. Only an atom cookie
                // crosses ETF; arbitrary raw cookie graphs remain in auth.
                let value = callback
                    .apply(
                        Atom::known("dreamvm_boot_driver"),
                        Atom::known("auth_cookie_for_handshake"),
                        vec![Term::Atom(peer_node.clone().into())],
                    )
                    .await
                    .map_err(|_| CookieResolverError::Unavailable)?;
                match &value {
                    // This query was admitted against an actual auth owner.
                    // Its disappearance selects OTP's absent-auth cookie, never
                    // an unmanaged seed or the transport construction cookie.
                    Term::Atom(tag) if tag.as_str() == "absent" => {
                        return Ok(Some("nocookie".to_owned()));
                    }
                    Term::Atom(tag) if tag.as_str() == "invalid" => {
                        return Err(CookieResolverError::InvalidCookie);
                    }
                    Term::Tuple(pair) if pair.len() == 2 => {
                        if let (Term::Atom(tag), Term::Atom(cookie)) = (&pair[0], &pair[1])
                            && tag.as_str() == "cookie"
                        {
                            return Ok(Some(cookie.as_str().to_owned()));
                        }
                        return Err(CookieResolverError::Unavailable);
                    }
                    _ => return Err(CookieResolverError::Unavailable),
                }
            }
            native_cookie_for(&registries, &peer_node)
        })
    }

    fn requires_vm_progress(&self) -> bool {
        self.callback.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{PersistentRoot, PortableImmediate};

    fn registries() -> Arc<VmRegistries> {
        Arc::new(VmRegistries::new().expect("qualified test VM clock"))
    }

    fn peer() -> NodeName {
        NodeName::parse("peer@host").expect("valid node name")
    }

    #[test]
    fn empty_store_has_no_opinion() {
        let resolver = VmCookieResolver::new(registries());
        assert_eq!(native_cookie_for(&resolver.registries, &peer()), Ok(None));
    }

    #[test]
    fn explicit_empty_default_and_override_have_an_opinion() {
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known(""),
        ));
        let resolver = VmCookieResolver::new(Arc::clone(&vm));
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Ok(Some(String::new()))
        );
        let mut store = vm.cookies.write().unwrap();
        store.default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("construction_override"),
        ));
        let selected = store
            .per_node
            .prepare_independent_put(
                PersistentRoot::inline(PortableImmediate::atom(peer().into())),
                PersistentRoot::inline(PortableImmediate::atom(erly_symbols::Atom::known(""))),
            )
            .unwrap_or_else(|_| panic!("prepare empty cookie override"));
        let (next, unused_pair, unused_key) = selected.into_point_parts();
        let old = std::mem::replace(&mut store.per_node, next);
        drop(store);
        drop((old, unused_pair, unused_key));
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Ok(Some(String::new()))
        );
    }

    #[test]
    fn default_cookie_applies_to_every_peer() {
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
            erly_symbols::Atom::known("shared"),
        ));
        let resolver = VmCookieResolver::new(vm);
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Ok(Some("shared".to_owned()))
        );
    }

    #[test]
    fn per_node_override_wins_over_the_default() {
        let vm = registries();
        {
            let mut store = vm.cookies.write().unwrap();
            store.default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
                erly_symbols::Atom::known("shared"),
            ));
            let selected = store
                .per_node
                .prepare_independent_put(
                    PersistentRoot::inline(PortableImmediate::atom(erly_symbols::Atom::known(
                        "peer@host",
                    ))),
                    PersistentRoot::inline(PortableImmediate::atom(erly_symbols::Atom::known(
                        "private",
                    ))),
                )
                .unwrap_or_else(|_| panic!("prepare peer cookie override"));
            let (next, unused_pair, unused_key) = selected.into_point_parts();
            let old = std::mem::replace(&mut store.per_node, next);
            drop(store);
            drop((old, unused_pair, unused_key));
        }
        let resolver = VmCookieResolver::new(vm);
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Ok(Some("private".to_owned()))
        );
        let other = NodeName::parse("other@host").expect("valid node name");
        assert_eq!(
            native_cookie_for(&resolver.registries, &other),
            Ok(Some("shared".to_owned()))
        );
    }
    #[test]
    fn a_present_nonatom_cookie_never_uses_the_construction_fallback() {
        use dreamvm_term::OwnedTerm;
        use erly_erldist::CookieResolverError;
        let vm = registries();
        vm.cookies.write().unwrap().default_cookie = Some(OwnedTerm::portable_nil());
        let resolver = VmCookieResolver::new(Arc::clone(&vm));
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Err(CookieResolverError::InvalidCookie)
        );
        {
            let mut store = vm.cookies.write().unwrap();
            store.default_cookie = Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "shared",
            )));
            let selected = store
                .per_node
                .prepare_independent_put(
                    PersistentRoot::inline(PortableImmediate::atom(peer().into())),
                    PersistentRoot::inline(PortableImmediate::small(7).unwrap()),
                )
                .unwrap_or_else(|_| panic!("prepare invalid cookie control"));
            let (next, unused_pair, unused_key) = selected.into_point_parts();
            let old = std::mem::replace(&mut store.per_node, next);
            drop(store);
            drop((old, unused_pair, unused_key));
        }
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Err(CookieResolverError::InvalidCookie)
        );
        vm.cookies.write().unwrap().owner = CookieOwner::Absent;
        assert_eq!(
            native_cookie_for(&resolver.registries, &peer()),
            Ok(Some("nocookie".to_owned()))
        );
    }
}
